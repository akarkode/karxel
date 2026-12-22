use crate::chunk::RawCell;
use crate::storage::Storage;
use crate::text::TextIndex;
use crate::view::{ChunkPos, Replacement, SheetView, StoredChunk, check_col, chunk_spans, locate};
use crate::{
    Bitmap, CHUNK_ROWS, CellError, CellRange, CellRef, CellValue, Chunk, CoreError, MAX_COLS,
    MAX_ROWS, NumberFormat, RowBatch, TextId,
};
use hashbrown::HashTable;
use std::sync::Arc;

const EDIT_HEADROOM: usize = CHUNK_ROWS * 16;
const MAX_UNDO_CELLS: u64 = 1_024;

pub struct Sheet {
    pub(crate) storage: Arc<Storage>,
    pub(crate) view: SheetView,
    text_index: TextIndex,
}

impl Sheet {
    pub fn new(storage: Arc<Storage>) -> Self {
        Self {
            view: SheetView::default(),
            text_index: TextIndex::new(Arc::clone(&storage)),
            storage,
        }
    }

    pub fn view(&self) -> &SheetView {
        &self.view
    }

    pub fn snapshot(&self) -> SheetView {
        self.view.clone()
    }

    pub fn set_number_format(&mut self, col: u16, format: NumberFormat) -> Result<(), CoreError> {
        check_col(col)?;
        let col = usize::from(col);
        if self.view.formats.len() <= col {
            self.view.formats.resize(col + 1, NumberFormat::default());
        }
        self.view.formats[col] = format;
        Ok(())
    }

    pub fn set(&mut self, at: CellRef, value: CellValue<'_>) -> Result<Change, CoreError> {
        let (pos, _) = locate(at)?;
        let cell = match RawCell::from(value) {
            RawCell::Inline(text) if !self.stores_text_inline(pos)? => self
                .text_index
                .intern(&mut self.view.texts, text)
                .map_or(RawCell::Inline(text), RawCell::Pooled),
            cell => cell,
        };
        let previous = self.write_cell(at, cell)?;
        Ok(Change {
            range: CellRange::single(at),
            previous: Previous::Cell(at, previous),
        })
    }

    pub fn clear(&mut self, range: CellRange) -> Result<Change, CoreError> {
        locate(range.start)?;
        locate(range.end)?;
        let rows = range.start.row..self.view.row_count.min(range.end.row + 1);
        let mut replacements = Vec::new();
        for (index, span) in chunk_spans(rows) {
            for col in self.used_cols(range) {
                let pos = ChunkPos { col, index };
                let Some(stored) = self.view.stored(pos) else {
                    continue;
                };
                let rows = stored.rows as usize;
                let rest = if span.start == 0 && span.end >= rows {
                    None
                } else {
                    let chunk = stored.slot.load()?;
                    let rest = Chunk::assemble(rows, &self.view.texts, |row| {
                        if span.contains(&row) {
                            RawCell::Empty
                        } else {
                            chunk.cell(row)
                        }
                    })?;
                    StoredChunk::new(&self.storage, rest)?
                };
                replacements.push((pos, rest));
            }
        }
        self.install(range, replacements)
    }

    pub fn write(&mut self, batch: RowBatch) -> Result<Change, CoreError> {
        let RowBatch {
            first_row,
            columns,
            texts,
        } = batch;
        let cols = u16::try_from(columns.len())
            .ok()
            .filter(|&cols| cols <= MAX_COLS)
            .ok_or(CoreError::ColumnOutOfBounds(MAX_COLS))?;
        let rows = columns.iter().flatten().map(Chunk::rows).max().unwrap_or(0);
        let end_row = u32::try_from(rows)
            .ok()
            .and_then(|rows| first_row.checked_add(rows))
            .filter(|&end| end <= MAX_ROWS)
            .ok_or(CoreError::RowOutOfBounds(MAX_ROWS))?;
        let mut texts = BatchTexts::new(texts, &self.text_index);
        let mut replacements = Vec::new();
        for (col, chunk) in (0..cols).zip(columns) {
            if let Some(chunk) = chunk {
                let chunk = self.adopt_texts(chunk, &mut texts)?.normalize()?;
                self.place(col, first_row, chunk, &mut replacements)?;
            }
        }
        let range = CellRange {
            start: CellRef {
                row: first_row.min(MAX_ROWS - 1),
                col: 0,
            },
            end: CellRef {
                row: end_row.max(first_row + 1).min(MAX_ROWS) - 1,
                col: cols.max(1) - 1,
            },
        };
        self.install(range, replacements)
    }

    pub(crate) fn used_cols(&self, range: CellRange) -> std::ops::Range<u16> {
        range.start.col..(self.view.columns.len() as u16).min(range.end.col + 1)
    }

    fn stores_text_inline(&self, pos: ChunkPos) -> Result<bool, CoreError> {
        Ok(self
            .view
            .load(pos)?
            .is_some_and(|chunk| chunk.stores_text_inline()))
    }

    fn write_cell(&mut self, at: CellRef, cell: RawCell<'_>) -> Result<StoredCell, CoreError> {
        let (pos, row) = locate(at)?;
        let current_bytes = self
            .view
            .stored(pos)
            .map_or(0, |stored| stored.slot.heap_bytes());
        let _headroom = self
            .storage
            .reserve(EDIT_HEADROOM + current_bytes + cell.text(&self.view.texts).len())?;
        let texts = &self.view.texts;
        let edit = |chunk: &mut Chunk| {
            let previous = StoredCell::from(chunk.cell(row));
            chunk.write(row, cell, texts)?;
            Ok((previous, chunk.rows() as u32))
        };
        let stored = self
            .view
            .columns
            .get_mut(usize::from(pos.col))
            .and_then(|column| column.get_mut(pos.index as usize))
            .and_then(Option::as_mut);
        let previous = match stored {
            Some(stored) if Arc::strong_count(&stored.slot) == 1 => {
                let (previous, rows) = stored.slot.edit(edit)?;
                stored.rows = rows;
                if rows == 0 {
                    self.view.replace(pos, None);
                }
                previous
            }
            Some(stored) => {
                let mut chunk = Chunk::clone(&*stored.slot.load()?);
                let (previous, _) = edit(&mut chunk)?;
                let copy = StoredChunk::new(&self.storage, chunk)?;
                self.view.replace(pos, copy);
                previous
            }
            None => {
                let mut chunk = Chunk::empty();
                let (previous, _) = edit(&mut chunk)?;
                let created = StoredChunk::new(&self.storage, chunk)?;
                self.view.replace(pos, created);
                previous
            }
        };
        if cell == RawCell::Empty {
            self.view.trim();
        } else {
            self.view.row_count = self.view.row_count.max(at.row + 1);
        }
        Ok(previous)
    }

    fn write_cells(
        &mut self,
        cells: &[(CellRef, StoredCell)],
    ) -> Result<Vec<(CellRef, StoredCell)>, CoreError> {
        let mut previous = Vec::with_capacity(cells.len());
        let mut replacements = Vec::new();
        let same_chunk = |a: &(CellRef, StoredCell), b: &(CellRef, StoredCell)| {
            a.0.col == b.0.col && a.0.row / CHUNK_ROWS as u32 == b.0.row / CHUNK_ROWS as u32
        };
        for group in cells.chunk_by(same_chunk) {
            let (pos, _) = locate(group[0].0)?;
            let mut chunk = self
                .view
                .load(pos)?
                .map_or_else(Chunk::empty, |chunk| Chunk::clone(&chunk));
            for (at, cell) in group {
                let (_, row) = locate(*at)?;
                previous.push((*at, StoredCell::from(chunk.cell(row))));
                chunk.write(row, cell.raw(), &self.view.texts)?;
            }
            chunk.shrink();
            replacements.push((pos, StoredChunk::new(&self.storage, chunk)?));
        }
        self.view.swap(replacements);
        Ok(previous)
    }

    fn install(
        &mut self,
        range: CellRange,
        replacements: Vec<Replacement>,
    ) -> Result<Change, CoreError> {
        let rows = u64::from(range.end.row - range.start.row) + 1;
        let cols = u64::from(range.end.col - range.start.col) + 1;
        let previous = if rows * cols <= MAX_UNDO_CELLS {
            let cells = self.copy_cells(range)?;
            self.view.swap(replacements);
            Previous::Cells(cells)
        } else {
            Previous::Chunks(self.view.swap(replacements))
        };
        Ok(Change { range, previous })
    }

    fn copy_cells(&self, range: CellRange) -> Result<Vec<(CellRef, StoredCell)>, CoreError> {
        let mut cells = Vec::new();
        for col in range.start.col..=range.end.col {
            for (index, span) in chunk_spans(range.start.row..range.end.row + 1) {
                let chunk = self.view.load(ChunkPos { col, index })?;
                cells.extend(span.map(|row| {
                    let at = CellRef {
                        row: index * CHUNK_ROWS as u32 + row as u32,
                        col,
                    };
                    let cell = chunk
                        .as_deref()
                        .map_or(StoredCell::Empty, |chunk| chunk.cell(row).into());
                    (at, cell)
                }));
            }
        }
        Ok(cells)
    }

    fn place(
        &self,
        col: u16,
        first_row: u32,
        chunk: Chunk,
        replacements: &mut Vec<Replacement>,
    ) -> Result<(), CoreError> {
        let end_row = first_row + chunk.rows() as u32;
        let spans = chunk_spans(first_row..end_row);
        if let [(index, span)] = spans.as_slice()
            && span.start == 0
            && self.view.stored(ChunkPos { col, index: *index }).is_none()
        {
            let pos = ChunkPos { col, index: *index };
            replacements.push((pos, StoredChunk::new(&self.storage, chunk)?));
            return Ok(());
        }
        for (index, span) in spans {
            let pos = ChunkPos { col, index };
            let current = self.view.load(pos)?;
            let current = current.as_deref();
            let rows = current.map_or(0, Chunk::rows).max(span.end);
            let batch_row = (index as usize * CHUNK_ROWS + span.start) - first_row as usize;
            let merged = Chunk::assemble(rows, &self.view.texts, |row| {
                let written = if span.contains(&row) {
                    chunk.cell(batch_row + row - span.start)
                } else {
                    RawCell::Empty
                };
                match (written, current) {
                    (RawCell::Empty, Some(current)) => current.cell(row),
                    _ => written,
                }
            })?;
            replacements.push((pos, StoredChunk::new(&self.storage, merged)?));
        }
        Ok(())
    }

    fn adopt_texts(&mut self, chunk: Chunk, texts: &mut BatchTexts) -> Result<Chunk, CoreError> {
        let Chunk::Text { ids } = chunk else {
            return Ok(chunk);
        };
        let positions = ids
            .into_iter()
            .map(|id| texts.position(id?))
            .collect::<Vec<_>>();
        if texts.repeat_often(&positions)
            && let Some(ids) = self.pool_texts(&positions, texts)
        {
            return Ok(Chunk::Text { ids });
        }
        Chunk::assemble(positions.len(), &self.view.texts, |row| {
            positions[row].map_or(RawCell::Empty, |position| {
                RawCell::Inline(&texts.texts[position])
            })
        })
    }

    fn pool_texts(
        &mut self,
        positions: &[Option<usize>],
        texts: &mut BatchTexts,
    ) -> Option<Vec<Option<TextId>>> {
        positions
            .iter()
            .map(|&position| {
                let Some(position) = position else {
                    return Some(None);
                };
                if texts.pooled[position].is_none() {
                    texts.pooled[position] = self
                        .text_index
                        .intern(&mut self.view.texts, &texts.texts[position]);
                }
                texts.pooled[position].map(Some)
            })
            .collect()
    }
}

struct BatchTexts {
    texts: Vec<Box<str>>,
    first_equal: Vec<usize>,
    pooled: Vec<Option<TextId>>,
}

impl BatchTexts {
    fn new(texts: Vec<Box<str>>, index: &TextIndex) -> Self {
        let mut seen = HashTable::with_capacity(texts.len());
        let first_equal = texts
            .iter()
            .enumerate()
            .map(|(position, text)| {
                *seen
                    .entry(
                        index.hash(text),
                        |&other: &usize| texts[other] == *text,
                        |&other| index.hash(&texts[other]),
                    )
                    .or_insert(position)
                    .get()
            })
            .collect();
        Self {
            pooled: vec![None; texts.len()],
            first_equal,
            texts,
        }
    }

    fn position(&self, id: TextId) -> Option<usize> {
        self.first_equal.get(id.0.get() as usize - 1).copied()
    }

    fn repeat_often(&self, positions: &[Option<usize>]) -> bool {
        let mut seen = Bitmap::default();
        let mut used = 0;
        for &position in positions.iter().flatten() {
            seen.set(position, true);
            used += 1;
        }
        seen.count_ones() * 2 <= used
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum StoredCell {
    Empty,
    Number(f64),
    Bool(bool),
    Pooled(TextId),
    Inline(Box<str>),
    Error(CellError),
}

impl StoredCell {
    fn raw(&self) -> RawCell<'_> {
        match self {
            Self::Empty => RawCell::Empty,
            Self::Number(number) => RawCell::Number(*number),
            Self::Bool(flag) => RawCell::Bool(*flag),
            Self::Pooled(id) => RawCell::Pooled(*id),
            Self::Inline(text) => RawCell::Inline(text),
            Self::Error(error) => RawCell::Error(*error),
        }
    }

    fn heap_bytes(&self) -> usize {
        match self {
            Self::Inline(text) => text.len(),
            _ => 0,
        }
    }
}

impl From<RawCell<'_>> for StoredCell {
    fn from(cell: RawCell<'_>) -> Self {
        match cell {
            RawCell::Empty => Self::Empty,
            RawCell::Number(number) => Self::Number(number),
            RawCell::Bool(flag) => Self::Bool(flag),
            RawCell::Pooled(id) => Self::Pooled(id),
            RawCell::Inline(text) => Self::Inline(text.into()),
            RawCell::Error(error) => Self::Error(error),
        }
    }
}

pub struct Change {
    pub(crate) range: CellRange,
    pub(crate) previous: Previous,
}

pub(crate) enum Previous {
    Cell(CellRef, StoredCell),
    Cells(Vec<(CellRef, StoredCell)>),
    Chunks(Vec<Replacement>),
    Order(Vec<u32>),
}

impl Change {
    pub fn range(&self) -> CellRange {
        self.range
    }

    pub fn heap_bytes(&self) -> usize {
        size_of::<Self>()
            + match &self.previous {
                Previous::Cell(_, cell) => cell.heap_bytes(),
                Previous::Cells(cells) => {
                    cells.capacity() * size_of::<(CellRef, StoredCell)>()
                        + cells
                            .iter()
                            .map(|(_, cell)| cell.heap_bytes())
                            .sum::<usize>()
                }
                Previous::Chunks(chunks) => chunks.capacity() * size_of::<Replacement>(),
                Previous::Order(order) => order.capacity() * size_of::<u32>(),
            }
    }

    pub fn revert(&self, sheet: &mut Sheet) -> Result<Self, CoreError> {
        let previous = match &self.previous {
            Previous::Cell(at, cell) => Previous::Cell(*at, sheet.write_cell(*at, cell.raw())?),
            Previous::Cells(cells) => Previous::Cells(sheet.write_cells(cells)?),
            Previous::Chunks(chunks) => Previous::Chunks(sheet.view.swap(chunks.clone())),
            Previous::Order(order) => Previous::Order(sheet.reorder(self.range, order)?),
        };
        Ok(Self {
            range: self.range,
            previous,
        })
    }
}
