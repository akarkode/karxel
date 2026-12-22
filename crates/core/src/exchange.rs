use crate::{CellRef, CellValue, Chunk, ChunkStats, CoreError, NumberFormat, SheetId, TextId};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum ChunkState {
    Empty,
    Ready(Arc<Chunk>),
    Loading,
}

pub trait SheetRead: Send + Sync {
    fn row_count(&self) -> u32;
    fn col_count(&self) -> u16;
    fn poll_chunk(&self, col: u16, index: u32) -> Result<ChunkState, CoreError>;
    fn load_chunk(&self, col: u16, index: u32) -> Result<Option<Arc<Chunk>>, CoreError>;
    fn value_in<'a>(&'a self, chunk: &'a Chunk, row_in_chunk: usize) -> CellValue<'a>;
    fn stats(&self, col: u16, index: u32) -> ChunkStats;
    fn text(&self, id: TextId) -> &str;
    fn number_format(&self, col: u16) -> NumberFormat;
}

pub struct RowBatch {
    pub first_row: u32,
    pub columns: Vec<Option<Chunk>>,
    pub texts: Vec<Box<str>>,
}

#[derive(Clone, Copy, Debug)]
pub enum FormulaText<'a> {
    Single(&'a str),
    SharedAnchor { group: u32, text: &'a str },
    SharedMember { group: u32 },
}

pub trait ImportSink: Send {
    fn reserve_memory(&mut self, bytes: usize) -> Result<(), CoreError>;
    fn add_sheet(&mut self, name: &str) -> Result<SheetId, CoreError>;
    fn append(&mut self, sheet: SheetId, batch: RowBatch) -> Result<(), CoreError>;
    fn formula(
        &mut self,
        sheet: SheetId,
        at: CellRef,
        text: FormulaText<'_>,
    ) -> Result<(), CoreError>;
    fn set_number_format(
        &mut self,
        sheet: SheetId,
        col: u16,
        format: NumberFormat,
    ) -> Result<(), CoreError>;
}

pub trait ExportSource: Send + Sync {
    fn sheets(&self) -> &[SheetId];
    fn sheet_name(&self, sheet: SheetId) -> Result<&str, CoreError>;
    fn sheet(&self, sheet: SheetId) -> Result<&dyn SheetRead, CoreError>;
    fn formula_at(&self, sheet: SheetId, at: CellRef) -> Option<String>;
}

pub trait Progress: Send + Sync {
    fn advance(&self, bytes_done: u64, bytes_total: u64);
    fn is_cancelled(&self) -> bool;
}

pub type SharedExport = Arc<dyn ExportSource>;
