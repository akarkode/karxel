use crate::chunk::RawCell;
use crate::sheet::{Change, Previous, Sheet};
use crate::view::{ChunkPos, Replacement, SheetView, StoredChunk, check_col, chunk_spans, locate};
use crate::{CHUNK_ROWS, CellRange, Chunk, CoreError};
use rayon::prelude::*;
use std::cmp::Ordering;
use std::ops::Range;
use std::sync::Arc;

const NUMBER: u8 = 0;
const TEXT: u8 = 1;
const BOOL: u8 = 2;
const ERROR: u8 = 3;
const EMPTY: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortKey {
    pub col: u16,
    pub descending: bool,
}

#[derive(Clone, Copy)]
struct RowKey {
    bits: u64,
    row: u32,
    class: u8,
}

impl RowKey {
    const EMPTY: Self = Self {
        bits: 0,
        row: 0,
        class: EMPTY,
    };

    fn new(row: u32, cell: RawCell<'_>, view: &SheetView) -> Self {
        let (class, bits) = match cell {
            RawCell::Empty => (EMPTY, 0),
            RawCell::Number(number) => (NUMBER, number_bits(number)),
            RawCell::Bool(flag) => (BOOL, u64::from(flag)),
            RawCell::Error(error) => (ERROR, error as u64),
            RawCell::Pooled(_) | RawCell::Inline(_) => {
                (TEXT, folded_prefix(cell.text(&view.texts)))
            }
        };
        Self { bits, row, class }
    }
}

struct TextChunks<'a> {
    view: &'a SheetView,
    first_index: usize,
    chunks: Vec<Option<Arc<Chunk>>>,
}

impl TextChunks<'_> {
    fn text(&self, row: u32) -> &str {
        let index = row as usize / CHUNK_ROWS - self.first_index;
        self.chunks[index].as_deref().map_or("", |chunk| {
            chunk.cell(row as usize % CHUNK_ROWS).text(&self.view.texts)
        })
    }

    fn compare(&self, a: &RowKey, b: &RowKey) -> Ordering {
        a.class
            .cmp(&b.class)
            .then(a.bits.cmp(&b.bits))
            .then_with(|| match a.class {
                TEXT => compare_folded(self.text(a.row), self.text(b.row)),
                _ => Ordering::Equal,
            })
    }
}

impl Sheet {
    pub fn sort(&mut self, range: CellRange, key: SortKey) -> Result<Change, CoreError> {
        locate(range.start)?;
        locate(range.end)?;
        check_col(key.col)?;
        let rows = range.start.row..self.view.row_count.min(range.end.row + 1);
        let order = self.sorted_order(rows, key)?;
        Ok(Change {
            range,
            previous: Previous::Order(self.reorder(range, &order)?),
        })
    }

    pub(crate) fn reorder(
        &mut self,
        range: CellRange,
        order: &[u32],
    ) -> Result<Vec<u32>, CoreError> {
        let first_row = range.start.row;
        let mut inverse = vec![0; order.len()];
        for (target, &source) in (0..).zip(order) {
            inverse[source as usize] = target;
        }
        let mut replacements = Vec::new();
        for col in self.used_cols(range) {
            replacements.extend(self.reordered_column(col, first_row, order)?);
        }
        self.view.swap(replacements);
        Ok(inverse)
    }

    fn sorted_order(&self, rows: Range<u32>, key: SortKey) -> Result<Vec<u32>, CoreError> {
        let first_row = rows.start;
        let _key_memory = self.storage.reserve(rows.len() * size_of::<RowKey>())?;
        let mut keys = vec![RowKey::EMPTY; rows.len()];
        let chunks = split_by_chunk(&mut keys, first_row)
            .into_par_iter()
            .map(|(index, span, keys)| {
                let chunk = self.view.load(ChunkPos {
                    col: key.col,
                    index,
                })?;
                for (row, slot) in span.zip(keys) {
                    let cell = chunk
                        .as_deref()
                        .map_or(RawCell::Empty, |chunk| chunk.cell(row));
                    let row = index * CHUNK_ROWS as u32 + row as u32;
                    *slot = RowKey::new(row, cell, &self.view);
                }
                Ok(chunk.filter(|chunk| chunk.has_text()))
            })
            .collect::<Result<Vec<_>, CoreError>>()?;
        let texts = TextChunks {
            view: &self.view,
            first_index: first_row as usize / CHUNK_ROWS,
            chunks,
        };
        keys.par_sort_unstable_by(|a, b| {
            let order = if key.descending && a.class != EMPTY && b.class != EMPTY {
                texts.compare(b, a)
            } else {
                texts.compare(a, b)
            };
            order.then(a.row.cmp(&b.row))
        });
        Ok(keys.par_iter().map(|key| key.row - first_row).collect())
    }

    fn reordered_column(
        &self,
        col: u16,
        first_row: u32,
        order: &[u32],
    ) -> Result<Vec<Replacement>, CoreError> {
        let spans = chunk_spans(first_row..first_row + order.len() as u32);
        let has_data = |&(index, _): &(u32, _)| self.view.stored(ChunkPos { col, index }).is_some();
        if !spans.iter().any(has_data) {
            return Ok(Vec::new());
        }
        let first_index = first_row as usize / CHUNK_ROWS;
        let sources = spans
            .par_iter()
            .map(|&(index, _)| self.view.load(ChunkPos { col, index }))
            .collect::<Result<Vec<_>, CoreError>>()?;
        let source_cell = |row: usize| {
            sources[row / CHUNK_ROWS - first_index]
                .as_deref()
                .map_or(RawCell::Empty, |chunk| chunk.cell(row % CHUNK_ROWS))
        };
        spans
            .into_par_iter()
            .map(|(index, span)| {
                let pos = ChunkPos { col, index };
                let chunk_start = index as usize * CHUNK_ROWS;
                let current_rows = self.view.stored(pos).map_or(0, |stored| stored.rows);
                let rows = span.end.max(current_rows as usize);
                let chunk = Chunk::assemble(rows, &self.view.texts, |row| {
                    let source = if span.contains(&row) {
                        let target = chunk_start + row - first_row as usize;
                        first_row as usize + order[target] as usize
                    } else {
                        chunk_start + row
                    };
                    source_cell(source)
                })?;
                Ok((pos, StoredChunk::new(&self.storage, chunk)?))
            })
            .collect()
    }
}

type ChunkSlice<'a, T> = (u32, Range<usize>, &'a mut [T]);

fn split_by_chunk<T>(mut items: &mut [T], first_row: u32) -> Vec<ChunkSlice<'_, T>> {
    chunk_spans(first_row..first_row + items.len() as u32)
        .into_iter()
        .map(|(index, span)| {
            let (part, rest) = std::mem::take(&mut items).split_at_mut(span.len());
            items = rest;
            (index, span, part)
        })
        .collect()
}

fn number_bits(number: f64) -> u64 {
    let bits = (number + 0.0).to_bits();
    if bits >> 63 == 1 {
        !bits
    } else {
        bits | 1 << 63
    }
}

fn folded_prefix(text: &str) -> u64 {
    let mut prefix = [0; 8];
    let mut len = 0;
    for letter in text.chars().flat_map(char::to_lowercase) {
        for &byte in letter.encode_utf8(&mut [0; 4]).as_bytes() {
            if len == prefix.len() {
                return u64::from_be_bytes(prefix);
            }
            prefix[len] = byte;
            len += 1;
        }
    }
    u64::from_be_bytes(prefix)
}

fn compare_folded(a: &str, b: &str) -> Ordering {
    if std::ptr::eq(a, b) {
        Ordering::Equal
    } else if a.is_ascii() && b.is_ascii() {
        let a = a.bytes().map(|byte| byte.to_ascii_lowercase());
        a.cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()))
    } else {
        let a = a.chars().flat_map(char::to_lowercase);
        a.cmp(b.chars().flat_map(char::to_lowercase))
    }
}
