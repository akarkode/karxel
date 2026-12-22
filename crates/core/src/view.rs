use crate::storage::{Slot, Storage};
use crate::text::TextSegments;
use crate::{
    CHUNK_ROWS, CellRef, CellValue, Chunk, ChunkState, ChunkStats, CoreError, MAX_COLS, MAX_ROWS,
    NumberFormat, SheetRead, TextId,
};
use rayon::prelude::*;
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct StoredChunk {
    pub(crate) slot: Arc<Slot>,
    pub(crate) rows: u32,
}

impl StoredChunk {
    pub(crate) fn new(storage: &Arc<Storage>, chunk: Chunk) -> Result<Option<Self>, CoreError> {
        let rows = chunk.rows() as u32;
        if rows == 0 {
            return Ok(None);
        }
        let slot = Slot::new(storage, chunk)?;
        Ok(Some(Self { slot, rows }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ChunkPos {
    pub(crate) col: u16,
    pub(crate) index: u32,
}

pub(crate) type Replacement = (ChunkPos, Option<StoredChunk>);

#[derive(Clone, Default)]
pub struct SheetView {
    pub(crate) columns: Vec<Vec<Option<StoredChunk>>>,
    pub(crate) formats: Vec<NumberFormat>,
    pub(crate) texts: TextSegments,
    pub(crate) row_count: u32,
}

impl SheetView {
    pub fn with_value<T>(
        &self,
        at: CellRef,
        read: impl FnOnce(CellValue<'_>) -> T,
    ) -> Result<T, CoreError> {
        let (pos, row) = locate(at)?;
        let chunk = self.load(pos)?;
        Ok(read(chunk.as_deref().map_or(CellValue::Empty, |chunk| {
            chunk.cell(row).value(&self.texts)
        })))
    }

    pub fn filter_rows(
        &self,
        rows: Range<u32>,
        col: u16,
        keep: impl Fn(CellValue<'_>) -> bool + Sync,
    ) -> Result<Vec<u32>, CoreError> {
        check_col(col)?;
        let rows = rows.start..rows.end.min(self.row_count);
        let kept = chunk_spans(rows)
            .into_par_iter()
            .map(|(index, span)| {
                let first_row = index * CHUNK_ROWS as u32;
                let chunk = self.load(ChunkPos { col, index })?;
                let kept = span.filter(|&row| {
                    keep(
                        chunk
                            .as_deref()
                            .map_or(CellValue::Empty, |chunk| chunk.cell(row).value(&self.texts)),
                    )
                });
                Ok(kept.map(|row| first_row + row as u32).collect())
            })
            .collect::<Result<Vec<Vec<u32>>, CoreError>>()?;
        Ok(kept.concat())
    }

    pub(crate) fn stored(&self, pos: ChunkPos) -> Option<&StoredChunk> {
        self.columns
            .get(usize::from(pos.col))?
            .get(pos.index as usize)?
            .as_ref()
    }

    pub(crate) fn load(&self, pos: ChunkPos) -> Result<Option<Arc<Chunk>>, CoreError> {
        self.stored(pos)
            .map(|stored| stored.slot.load())
            .transpose()
    }

    pub(crate) fn swap(&mut self, replacements: Vec<Replacement>) -> Vec<Replacement> {
        let previous = replacements
            .into_iter()
            .map(|(pos, stored)| (pos, self.replace(pos, stored)))
            .collect();
        self.trim();
        previous
    }

    pub(crate) fn replace(
        &mut self,
        pos: ChunkPos,
        stored: Option<StoredChunk>,
    ) -> Option<StoredChunk> {
        let col = usize::from(pos.col);
        let index = pos.index as usize;
        if self.stored(pos).is_none() {
            stored.as_ref()?;
            if self.columns.len() <= col {
                self.columns.resize_with(col + 1, Vec::new);
            }
            if self.columns[col].len() <= index {
                self.columns[col].resize_with(index + 1, || None);
            }
        }
        std::mem::replace(&mut self.columns[col][index], stored)
    }

    pub(crate) fn trim(&mut self) {
        for column in &mut self.columns {
            while column.last().is_some_and(Option::is_none) {
                column.pop();
            }
        }
        while self.columns.last().is_some_and(Vec::is_empty) {
            self.columns.pop();
        }
        self.row_count = self
            .columns
            .iter()
            .filter_map(|column| {
                let last = column.last()?.as_ref()?;
                Some((column.len() - 1) as u32 * CHUNK_ROWS as u32 + last.rows)
            })
            .max()
            .unwrap_or(0);
    }
}

impl SheetRead for SheetView {
    fn row_count(&self) -> u32 {
        self.row_count
    }

    fn col_count(&self) -> u16 {
        self.columns.len() as u16
    }

    fn poll_chunk(&self, col: u16, index: u32) -> Result<ChunkState, CoreError> {
        self.stored(chunk_pos(col, index)?)
            .map_or(Ok(ChunkState::Empty), |stored| stored.slot.poll())
    }

    fn load_chunk(&self, col: u16, index: u32) -> Result<Option<Arc<Chunk>>, CoreError> {
        self.load(chunk_pos(col, index)?)
    }

    fn value_in<'a>(&'a self, chunk: &'a Chunk, row_in_chunk: usize) -> CellValue<'a> {
        chunk.cell(row_in_chunk).value(&self.texts)
    }

    fn stats(&self, col: u16, index: u32) -> ChunkStats {
        self.stored(ChunkPos { col, index })
            .map_or_else(ChunkStats::default, |stored| stored.slot.stats())
    }

    fn text(&self, id: TextId) -> &str {
        self.texts.get(id)
    }

    fn number_format(&self, col: u16) -> NumberFormat {
        self.formats
            .get(usize::from(col))
            .copied()
            .unwrap_or_default()
    }
}

pub(crate) fn locate(at: CellRef) -> Result<(ChunkPos, usize), CoreError> {
    check_col(at.col)?;
    if at.row >= MAX_ROWS {
        return Err(CoreError::RowOutOfBounds(at.row));
    }
    let index = at.row / CHUNK_ROWS as u32;
    Ok((
        ChunkPos { col: at.col, index },
        at.row as usize % CHUNK_ROWS,
    ))
}

pub(crate) fn check_col(col: u16) -> Result<(), CoreError> {
    if col < MAX_COLS {
        Ok(())
    } else {
        Err(CoreError::ColumnOutOfBounds(col))
    }
}

pub(crate) fn chunk_spans(rows: Range<u32>) -> Vec<(u32, Range<usize>)> {
    if rows.is_empty() {
        return Vec::new();
    }
    let chunk_rows = CHUNK_ROWS as u32;
    (rows.start / chunk_rows..=(rows.end - 1) / chunk_rows)
        .map(|index| {
            let first_row = index * chunk_rows;
            let start = rows.start.max(first_row) - first_row;
            let end = (rows.end - first_row).min(chunk_rows);
            (index, start as usize..end as usize)
        })
        .collect()
}

fn chunk_pos(col: u16, index: u32) -> Result<ChunkPos, CoreError> {
    check_col(col)?;
    if index >= MAX_ROWS / CHUNK_ROWS as u32 {
        return Err(CoreError::RowOutOfBounds(
            index.saturating_mul(CHUNK_ROWS as u32),
        ));
    }
    Ok(ChunkPos { col, index })
}
