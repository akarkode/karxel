use karxel_core::{CellRange, CellRef, CoreError, SharedExport, SheetId, SheetRead};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TemplateId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Axis {
    Relative(i32),
    Absolute(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RefTemplate {
    pub row: Axis,
    pub col: Axis,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Function {
    Sum,
    Average,
    Min,
    Max,
    Count,
    If,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormulaRun {
    pub sheet: SheetId,
    pub col: u16,
    pub rows: Range<u32>,
    pub template: TemplateId,
}

#[derive(Debug, thiserror::Error)]
pub enum FormulaError {
    #[error("syntax error at byte {offset}")]
    Syntax { offset: usize },
    #[error("unknown function {0}")]
    UnknownFunction(String),
    #[error("formula nesting exceeds {0} levels")]
    TooDeep(usize),
    #[error(transparent)]
    Core(#[from] CoreError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortOrder {
    Ascending,
    Descending,
}

pub enum Edit {
    Input {
        sheet: SheetId,
        at: CellRef,
        text: String,
    },
    Clear {
        sheet: SheetId,
        range: CellRange,
    },
    Paste {
        sheet: SheetId,
        from: CellBlock,
        at: CellRef,
    },
    PasteText {
        sheet: SheetId,
        at: CellRef,
        tsv: String,
    },
    Sort {
        sheet: SheetId,
        range: CellRange,
        key_col: u16,
        order: SortOrder,
    },
}

pub struct CellBlock {
    pub source: SharedExport,
    pub sheet: SheetId,
    pub range: CellRange,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalcStatus {
    Idle,
    Running { done_cells: u64, total_cells: u64 },
}

pub trait Engine {
    fn sheet(&self, sheet: SheetId) -> Result<&dyn SheetRead, FormulaError>;
    fn input_text(&self, sheet: SheetId, at: CellRef) -> Result<Option<String>, FormulaError>;
    fn apply(&mut self, edit: Edit) -> Result<CellRange, FormulaError>;
    fn undo(&mut self) -> Result<Option<CellRange>, FormulaError>;
    fn redo(&mut self) -> Result<Option<CellRange>, FormulaError>;
    fn copy(&self, sheet: SheetId, range: CellRange) -> Result<CellBlock, FormulaError>;
    fn poll(&mut self) -> CalcStatus;
    fn snapshot(&self) -> SharedExport;
}
