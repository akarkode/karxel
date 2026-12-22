mod address;
mod bitmap;
mod budget;
mod chunk;
mod error;
mod exchange;
mod history;
mod sheet;
mod sort;
mod spill;
mod storage;
mod text;
mod value;
mod view;

pub use address::{A1Range, A1Ref, AddressError, CellRange, CellRef, ColumnName};
pub use bitmap::Bitmap;
pub use budget::MemoryBudget;
pub use chunk::{Chunk, ChunkStats};
pub use error::CoreError;
pub use exchange::{
    ChunkState, ExportSource, FormulaText, ImportSink, Progress, RowBatch, SharedExport, SheetRead,
};
pub use history::History;
pub use sheet::{Change, Sheet};
pub use sort::SortKey;
pub use storage::{Reservation, Storage};
pub use value::{CellError, CellKind, CellValue, NumberFormat, TextId};
pub use view::SheetView;

pub const CHUNK_ROWS: usize = 65_536;
pub const MAX_ROWS: u32 = 134_217_728;
pub const MAX_COLS: u16 = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SheetId(pub u16);
