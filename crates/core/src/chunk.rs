use crate::text::TextSegments;
use crate::{Bitmap, CellError, CellKind, CellValue, CoreError, TextId};

const LANES: usize = 8;

#[derive(Clone, Debug)]
pub enum Chunk {
    Number {
        values: Vec<f64>,
        present: Bitmap,
    },
    Text {
        ids: Vec<Option<TextId>>,
    },
    InlineText {
        ends: Vec<u32>,
        bytes: String,
    },
    Bool {
        values: Bitmap,
        present: Bitmap,
    },
    Mixed {
        kinds: Vec<CellKind>,
        payloads: Vec<u64>,
        bytes: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChunkStats {
    pub sum: f64,
    pub min: f64,
    pub max: f64,
    pub numbers: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RawCell<'a> {
    Empty,
    Number(f64),
    Bool(bool),
    Pooled(TextId),
    Inline(&'a str),
    Error(CellError),
}

impl<'a> RawCell<'a> {
    pub(crate) fn value(self, texts: &'a TextSegments) -> CellValue<'a> {
        match self {
            Self::Empty => CellValue::Empty,
            Self::Number(number) => CellValue::Number(number),
            Self::Bool(flag) => CellValue::Bool(flag),
            Self::Pooled(id) => CellValue::Text(texts.get(id)),
            Self::Inline(text) => CellValue::Text(text),
            Self::Error(error) => CellValue::Error(error),
        }
    }

    pub(crate) fn text(self, texts: &'a TextSegments) -> &'a str {
        match self {
            Self::Pooled(id) => texts.get(id),
            Self::Inline(text) => text,
            _ => "",
        }
    }

    pub(crate) fn number(number: f64) -> Self {
        if number.is_finite() {
            Self::Number(number)
        } else {
            Self::Error(CellError::Num)
        }
    }
}

impl<'a> From<CellValue<'a>> for RawCell<'a> {
    fn from(value: CellValue<'a>) -> Self {
        match value {
            CellValue::Empty => Self::Empty,
            CellValue::Number(number) => Self::number(number),
            CellValue::Bool(flag) => Self::Bool(flag),
            CellValue::Text(text) => Self::Inline(text),
            CellValue::Error(error) => Self::Error(error),
        }
    }
}

impl Chunk {
    pub fn from_values<'a>(
        values: impl IntoIterator<Item = CellValue<'a>>,
    ) -> Result<Self, CoreError> {
        let texts = TextSegments::default();
        let mut chunk = Self::empty();
        for (row, value) in values.into_iter().enumerate() {
            chunk.write(row, value.into(), &texts)?;
        }
        Ok(chunk)
    }

    pub fn rows(&self) -> usize {
        match self {
            Self::Number { present, .. } | Self::Bool { present, .. } => present.end(),
            Self::Text { ids } => ids.iter().rposition(Option::is_some).map_or(0, next),
            Self::InlineText { ends, .. } => match ends.last() {
                Some(&used) if used > 0 => ends
                    .iter()
                    .rposition(|&end| end < used)
                    .map_or(1, |row| row + 2),
                _ => 0,
            },
            Self::Mixed { kinds, .. } => kinds
                .iter()
                .rposition(|&kind| kind != CellKind::Empty)
                .map_or(0, next),
        }
    }

    pub(crate) fn assemble<'a>(
        rows: usize,
        texts: &TextSegments,
        cell_at: impl Fn(usize) -> RawCell<'a>,
    ) -> Result<Self, CoreError> {
        let first_used = (0..rows).find(|&row| cell_at(row) != RawCell::Empty);
        let Some(first_used) = first_used else {
            return Ok(Self::empty());
        };
        let mut chunk = Self::matching(cell_at(first_used), rows);
        for row in first_used..rows {
            chunk.write(row, cell_at(row), texts)?;
        }
        chunk.shrink();
        Ok(chunk)
    }

    pub(crate) fn empty() -> Self {
        Self::Text { ids: Vec::new() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rows() == 0
    }

    pub(crate) fn has_text(&self) -> bool {
        !matches!(self, Self::Number { .. } | Self::Bool { .. })
    }

    pub(crate) fn stores_text_inline(&self) -> bool {
        matches!(self, Self::InlineText { .. } | Self::Mixed { .. })
    }

    pub(crate) fn cell(&self, row: usize) -> RawCell<'_> {
        match self {
            Self::Number { values, present } if present.get(row) => values
                .get(row)
                .map_or(RawCell::Empty, |&number| RawCell::number(number)),
            Self::Bool { values, present } if present.get(row) => RawCell::Bool(values.get(row)),
            Self::Number { .. } | Self::Bool { .. } => RawCell::Empty,
            Self::Text { ids } => ids
                .get(row)
                .copied()
                .flatten()
                .map_or(RawCell::Empty, RawCell::Pooled),
            Self::InlineText { ends, bytes } => match inline_text(ends, bytes, row) {
                "" => RawCell::Empty,
                text => RawCell::Inline(text),
            },
            Self::Mixed {
                kinds,
                payloads,
                bytes,
            } => match (kinds.get(row), payloads.get(row)) {
                (Some(&kind), Some(&payload)) => mixed_cell(kind, payload, bytes),
                _ => RawCell::Empty,
            },
        }
    }

    pub(crate) fn write(
        &mut self,
        row: usize,
        cell: RawCell<'_>,
        texts: &TextSegments,
    ) -> Result<(), CoreError> {
        if cell == RawCell::Empty && row >= self.stored_rows() {
            return Ok(());
        }
        if !self.accepts(cell, texts) {
            self.convert_for(cell, texts)?;
        }
        match self {
            Self::Number { values, present } => {
                let number = match cell {
                    RawCell::Number(number) => number,
                    _ => 0.0,
                };
                grow(values, row, 0.0);
                values[row] = number;
                present.set(row, cell != RawCell::Empty);
            }
            Self::Text { ids } => {
                grow(ids, row, None);
                ids[row] = match cell {
                    RawCell::Pooled(id) => Some(id),
                    _ => None,
                };
            }
            Self::InlineText { ends, bytes } => {
                write_inline(ends, bytes, row, cell.text(texts))?;
            }
            Self::Bool { values, present } => {
                values.set(row, cell == RawCell::Bool(true));
                present.set(row, cell != RawCell::Empty);
            }
            Self::Mixed {
                kinds,
                payloads,
                bytes,
            } => {
                let (kind, payload) = match cell {
                    RawCell::Empty => (CellKind::Empty, 0),
                    RawCell::Number(number) => (CellKind::Number, number.to_bits()),
                    RawCell::Bool(flag) => (CellKind::Bool, u64::from(flag)),
                    RawCell::Error(error) => (CellKind::Error, error as u64),
                    RawCell::Pooled(_) | RawCell::Inline(_) => (
                        CellKind::Text,
                        push_mixed_text(kinds, payloads, bytes, row, cell.text(texts))?,
                    ),
                };
                grow(kinds, row, CellKind::Empty);
                grow(payloads, row, 0);
                kinds[row] = kind;
                payloads[row] = payload;
            }
        }
        if cell == RawCell::Empty && row + 1 == self.stored_rows() {
            self.trim();
        }
        Ok(())
    }

    pub(crate) fn normalize(mut self) -> Result<Self, CoreError> {
        if !self.is_consistent() {
            let texts = TextSegments::default();
            self = Self::assemble(self.stored_rows(), &texts, |row| self.cell(row))?;
        }
        self.trim();
        self.shrink();
        Ok(self)
    }

    fn is_consistent(&self) -> bool {
        match self {
            Self::Number { values, present } => {
                present.end() <= values.len() && values.iter().all(|value| value.is_finite())
            }
            Self::InlineText { ends, bytes } => {
                ends.is_sorted()
                    && ends.last().map_or(0, |&end| end as usize) == bytes.len()
                    && ends.iter().all(|&end| bytes.is_char_boundary(end as usize))
            }
            Self::Mixed {
                kinds, payloads, ..
            } => kinds.len() == payloads.len(),
            Self::Text { .. } | Self::Bool { .. } => true,
        }
    }

    pub(crate) fn shrink(&mut self) {
        match self {
            Self::Number { values, present } => {
                values.shrink_to_fit();
                present.shrink();
            }
            Self::Text { ids } => ids.shrink_to_fit(),
            Self::InlineText { ends, bytes } => {
                ends.shrink_to_fit();
                bytes.shrink_to_fit();
            }
            Self::Bool { values, present } => {
                values.shrink();
                present.shrink();
            }
            Self::Mixed {
                kinds,
                payloads,
                bytes,
            } => {
                kinds.shrink_to_fit();
                payloads.shrink_to_fit();
                bytes.shrink_to_fit();
            }
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Number { values, present } => {
                values.capacity() * size_of::<f64>() + present.heap_bytes()
            }
            Self::Text { ids } => ids.capacity() * size_of::<Option<TextId>>(),
            Self::InlineText { ends, bytes } => {
                ends.capacity() * size_of::<u32>() + bytes.capacity()
            }
            Self::Bool { values, present } => values.heap_bytes() + present.heap_bytes(),
            Self::Mixed {
                kinds,
                payloads,
                bytes,
            } => kinds.capacity() + payloads.capacity() * size_of::<u64>() + bytes.capacity(),
        }
    }

    pub(crate) fn stats(&self) -> ChunkStats {
        let mut totals = Totals::default();
        match self {
            Self::Number { values, present } => {
                for (block, &word) in values.chunks(64).zip(present.words()) {
                    if word == u64::MAX && block.len() == 64 {
                        totals.add_block(block);
                    } else {
                        for (row, &number) in block.iter().enumerate() {
                            if word >> row & 1 == 1 {
                                totals.add(row, number);
                            }
                        }
                    }
                }
            }
            Self::Mixed {
                kinds, payloads, ..
            } => {
                for (row, (&kind, &payload)) in kinds.iter().zip(payloads).enumerate() {
                    if kind == CellKind::Number {
                        totals.add(row, f64::from_bits(payload));
                    }
                }
            }
            Self::Text { .. } | Self::InlineText { .. } | Self::Bool { .. } => {}
        }
        totals.finish()
    }

    fn stored_rows(&self) -> usize {
        match self {
            Self::Number { values, .. } => values.len(),
            Self::Text { ids } => ids.len(),
            Self::InlineText { ends, .. } => ends.len(),
            Self::Bool { present, .. } => present.end(),
            Self::Mixed { kinds, .. } => kinds.len(),
        }
    }

    fn accepts(&self, cell: RawCell<'_>, texts: &TextSegments) -> bool {
        match (self, cell) {
            (Self::Mixed { .. }, _)
            | (_, RawCell::Empty)
            | (Self::Number { .. }, RawCell::Number(_))
            | (Self::Text { .. }, RawCell::Pooled(_))
            | (Self::Bool { .. }, RawCell::Bool(_)) => true,
            (Self::InlineText { .. }, RawCell::Pooled(_) | RawCell::Inline(_)) => {
                !cell.text(texts).is_empty()
            }
            _ => false,
        }
    }

    fn convert_for(&mut self, cell: RawCell<'_>, texts: &TextSegments) -> Result<(), CoreError> {
        let mut converted = if self.is_empty() {
            Self::matching(cell, 0)
        } else if self.becomes_inline(cell, texts) {
            Self::empty_inline(self.stored_rows())
        } else {
            Self::empty_mixed(self.stored_rows())
        };
        for row in 0..self.stored_rows() {
            converted.write(row, self.cell(row), texts)?;
        }
        *self = converted;
        Ok(())
    }

    fn becomes_inline(&self, cell: RawCell<'_>, texts: &TextSegments) -> bool {
        match (self, cell) {
            (Self::Text { ids }, RawCell::Inline(text)) => {
                !text.is_empty() && ids.iter().flatten().all(|&id| !texts.get(id).is_empty())
            }
            _ => false,
        }
    }

    fn matching(cell: RawCell<'_>, capacity: usize) -> Self {
        match cell {
            RawCell::Number(_) => Self::Number {
                values: Vec::with_capacity(capacity),
                present: Bitmap::with_capacity(capacity),
            },
            RawCell::Bool(_) => Self::Bool {
                values: Bitmap::with_capacity(capacity),
                present: Bitmap::with_capacity(capacity),
            },
            RawCell::Inline(text) if !text.is_empty() => Self::empty_inline(capacity),
            RawCell::Empty | RawCell::Pooled(_) => Self::Text {
                ids: Vec::with_capacity(capacity),
            },
            RawCell::Inline(_) | RawCell::Error(_) => Self::empty_mixed(capacity),
        }
    }

    fn empty_inline(capacity: usize) -> Self {
        Self::InlineText {
            ends: Vec::with_capacity(capacity),
            bytes: String::new(),
        }
    }

    fn empty_mixed(capacity: usize) -> Self {
        Self::Mixed {
            kinds: Vec::with_capacity(capacity),
            payloads: Vec::with_capacity(capacity),
            bytes: String::new(),
        }
    }

    fn trim(&mut self) {
        let rows = self.rows();
        match self {
            Self::Number { values, present } => {
                values.truncate(rows);
                present.truncate(rows);
            }
            Self::Text { ids } => ids.truncate(rows),
            Self::InlineText { ends, bytes } => {
                ends.truncate(rows);
                bytes.truncate(ends.last().map_or(0, |&end| end as usize));
            }
            Self::Bool { values, present } => {
                values.truncate(rows);
                present.truncate(rows);
            }
            Self::Mixed {
                kinds,
                payloads,
                bytes,
            } => {
                kinds.truncate(rows);
                payloads.truncate(rows);
                if rows == 0 {
                    bytes.clear();
                }
            }
        }
    }
}

struct Totals {
    sums: [f64; LANES],
    min: [f64; LANES],
    max: [f64; LANES],
    numbers: u32,
}

impl Default for Totals {
    fn default() -> Self {
        Self {
            sums: [0.0; LANES],
            min: [f64::INFINITY; LANES],
            max: [f64::NEG_INFINITY; LANES],
            numbers: 0,
        }
    }
}

impl Totals {
    fn add(&mut self, row: usize, number: f64) {
        let lane = row % LANES;
        self.sums[lane] += number;
        self.min[lane] = self.min[lane].min(number);
        self.max[lane] = self.max[lane].max(number);
        self.numbers += 1;
    }

    fn add_block(&mut self, block: &[f64]) {
        let (groups, _) = block.as_chunks::<LANES>();
        for group in groups {
            for (lane, &number) in group.iter().enumerate() {
                self.sums[lane] += number;
                self.min[lane] = self.min[lane].min(number);
                self.max[lane] = self.max[lane].max(number);
            }
        }
        self.numbers += block.len() as u32;
    }

    fn finish(self) -> ChunkStats {
        if self.numbers == 0 {
            return ChunkStats::default();
        }
        ChunkStats {
            sum: self.sums.iter().sum(),
            min: self.min.into_iter().fold(f64::INFINITY, f64::min),
            max: self.max.into_iter().fold(f64::NEG_INFINITY, f64::max),
            numbers: self.numbers,
        }
    }
}

fn next(row: usize) -> usize {
    row + 1
}

fn grow<T: Clone>(values: &mut Vec<T>, row: usize, filler: T) {
    if row >= values.len() {
        values.resize(row + 1, filler);
    }
}

fn inline_text<'a>(ends: &[u32], bytes: &'a str, row: usize) -> &'a str {
    let start = match row.checked_sub(1) {
        Some(previous) => ends.get(previous).copied(),
        None => Some(0),
    };
    start
        .zip(ends.get(row))
        .and_then(|(start, &end)| bytes.get(start as usize..end as usize))
        .unwrap_or_default()
}

fn write_inline(
    ends: &mut Vec<u32>,
    bytes: &mut String,
    row: usize,
    text: &str,
) -> Result<(), CoreError> {
    let last = ends.last().copied().unwrap_or(0);
    grow(ends, row, last);
    let start = match row.checked_sub(1) {
        Some(previous) => ends[previous],
        None => 0,
    };
    let removed = ends[row] - start;
    offset(bytes.len() - removed as usize + text.len())?;
    bytes.replace_range(start as usize..(start + removed) as usize, text);
    let added = text.len() as u32;
    for end in &mut ends[row..] {
        *end = *end - removed + added;
    }
    Ok(())
}

fn push_mixed_text(
    kinds: &[CellKind],
    payloads: &mut [u64],
    bytes: &mut String,
    row: usize,
    text: &str,
) -> Result<u64, CoreError> {
    if bytes.len() + text.len() > bytes.capacity() {
        drop_unused_text(kinds, payloads, bytes, row);
    }
    let start = offset(bytes.len())?;
    offset(bytes.len() + text.len())?;
    bytes.push_str(text);
    Ok(u64::from(start) << 32 | text.len() as u64)
}

fn drop_unused_text(
    kinds: &[CellKind],
    payloads: &mut [u64],
    bytes: &mut String,
    replaced_row: usize,
) {
    let is_live = |row: usize| row != replaced_row && kinds[row] == CellKind::Text;
    let live = payloads
        .iter()
        .enumerate()
        .filter(|&(row, _)| is_live(row))
        .map(|(_, &payload)| payload as u32 as usize)
        .sum::<usize>();
    if live >= bytes.len() / 2 {
        return;
    }
    let mut kept = String::with_capacity(bytes.len());
    for (row, payload) in payloads.iter_mut().enumerate() {
        if is_live(row) {
            let text = mixed_text(*payload, bytes);
            *payload = (kept.len() as u64) << 32 | text.len() as u64;
            kept.push_str(text);
        }
    }
    *bytes = kept;
}

fn offset(position: usize) -> Result<u32, CoreError> {
    u32::try_from(position).map_err(|_| CoreError::OverBudget { needed: position })
}

fn mixed_text(payload: u64, bytes: &str) -> &str {
    let start = (payload >> 32) as usize;
    let len = payload as u32 as usize;
    bytes.get(start..start + len).unwrap_or_default()
}

fn mixed_cell(kind: CellKind, payload: u64, bytes: &str) -> RawCell<'_> {
    match kind {
        CellKind::Empty => RawCell::Empty,
        CellKind::Number => RawCell::number(f64::from_bits(payload)),
        CellKind::Bool => RawCell::Bool(payload != 0),
        CellKind::Text => RawCell::Inline(mixed_text(payload, bytes)),
        CellKind::Error => {
            RawCell::Error(CellError::from_code(payload).unwrap_or(CellError::Value))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CHUNK_ROWS;

    fn values(chunk: &Chunk) -> Vec<CellValue<'_>> {
        (0..chunk.rows())
            .map(|row| match chunk.cell(row) {
                RawCell::Inline(text) => CellValue::Text(text),
                cell => cell.value(empty_texts()),
            })
            .collect()
    }

    fn empty_texts() -> &'static TextSegments {
        static TEXTS: std::sync::LazyLock<TextSegments> =
            std::sync::LazyLock::new(TextSegments::default);
        &TEXTS
    }

    fn write(chunk: &mut Chunk, row: usize, cell: RawCell<'_>) {
        chunk.write(row, cell, empty_texts()).unwrap();
    }

    #[test]
    fn each_type_gets_a_compact_chunk() {
        let numbers = Chunk::from_values([CellValue::Empty, CellValue::Number(2.0)]).unwrap();
        assert!(matches!(numbers, Chunk::Number { .. }));
        let bools = Chunk::from_values([CellValue::Bool(true), CellValue::Bool(false)]).unwrap();
        assert!(matches!(bools, Chunk::Bool { .. }));
        let texts = Chunk::from_values([CellValue::Text("a"), CellValue::Empty]).unwrap();
        assert!(matches!(texts, Chunk::InlineText { .. }));
        assert_eq!((numbers.rows(), bools.rows(), texts.rows()), (2, 2, 1));
    }

    #[test]
    fn mixed_chunk_keeps_every_type() {
        let cells = [
            CellValue::Text("Price"),
            CellValue::Number(-1.5),
            CellValue::Empty,
            CellValue::Bool(true),
            CellValue::Error(CellError::Cycle),
            CellValue::Text(""),
            CellValue::Text("naïve"),
        ];
        let chunk = Chunk::from_values(cells).unwrap();
        assert!(matches!(chunk, Chunk::Mixed { .. }));
        assert_eq!(values(&chunk), cells);
    }

    #[test]
    fn inline_text_can_be_replaced_in_the_middle() {
        let mut chunk = Chunk::from_values(["one", "two", "three"].map(CellValue::Text)).unwrap();
        write(&mut chunk, 1, RawCell::Inline("twenty-two"));
        write(&mut chunk, 0, RawCell::Empty);
        write(&mut chunk, 5, RawCell::Inline("six"));
        assert_eq!(
            values(&chunk),
            [
                CellValue::Empty,
                CellValue::Text("twenty-two"),
                CellValue::Text("three"),
                CellValue::Empty,
                CellValue::Empty,
                CellValue::Text("six"),
            ]
        );
        write(&mut chunk, 5, RawCell::Empty);
        assert_eq!(chunk.rows(), 3);
    }

    #[test]
    fn rewriting_mixed_text_does_not_grow_without_bound() {
        let mut chunk = Chunk::from_values([CellValue::Number(1.0), CellValue::Text("x")]).unwrap();
        for number in 0..100_000 {
            write(&mut chunk, 1, RawCell::Inline(&number.to_string()));
        }
        assert_eq!(chunk.cell(1), RawCell::Inline("99999"));
        assert!(chunk.heap_bytes() < 1_024);
    }

    #[test]
    fn stats_cover_full_and_partial_words() {
        let mut chunk =
            Chunk::from_values((1..=1_000).map(|n| CellValue::Number(f64::from(n)))).unwrap();
        write(&mut chunk, 0, RawCell::Empty);
        write(&mut chunk, 999, RawCell::Empty);
        let expected = ChunkStats {
            sum: 499_499.0 - 1_000.0 + 999.0 + 1.0,
            min: 2.0,
            max: 999.0,
            numbers: 998,
        };
        assert_eq!(chunk.stats(), expected);
        write(&mut chunk, 0, RawCell::Bool(true));
        assert!(matches!(chunk, Chunk::Mixed { .. }));
        assert_eq!(chunk.stats(), expected);
        assert_eq!(Chunk::empty().stats(), ChunkStats::default());
    }

    #[test]
    fn full_chunks_have_the_planned_size() {
        let mut numbers =
            Chunk::from_values((0..CHUNK_ROWS).map(|_| CellValue::Number(1.0))).unwrap();
        numbers.shrink();
        assert_eq!(numbers.heap_bytes(), CHUNK_ROWS * 8 + CHUNK_ROWS / 8);
        let mut bools = Chunk::from_values((0..CHUNK_ROWS).map(|_| CellValue::Bool(true))).unwrap();
        bools.shrink();
        assert_eq!(bools.heap_bytes(), CHUNK_ROWS / 4);
    }

    #[test]
    fn malformed_chunks_are_repaired() {
        let numbers = Chunk::Number {
            values: vec![1.0, f64::NAN, f64::INFINITY],
            present: Bitmap::from_words(vec![0b1111]),
        };
        assert_eq!(
            values(&numbers.normalize().unwrap()),
            [
                CellValue::Number(1.0),
                CellValue::Error(CellError::Num),
                CellValue::Error(CellError::Num),
            ]
        );
        let texts = Chunk::InlineText {
            ends: vec![3, 1, 90],
            bytes: "aéb".to_owned(),
        };
        assert_eq!(values(&texts.normalize().unwrap()), [CellValue::Text("aé")]);
    }
}
