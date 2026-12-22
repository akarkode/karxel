use crate::SheetId;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("row {0} is outside the grid")]
    RowOutOfBounds(u32),
    #[error("column {0} is outside the grid")]
    ColumnOutOfBounds(u16),
    #[error("sheet {0:?} does not exist")]
    UnknownSheet(SheetId),
    #[error("text pool is full")]
    TextPoolFull,
    #[error("{needed} bytes do not fit in the memory budget")]
    OverBudget { needed: usize },
    #[error("spill file: {0}")]
    Spill(#[from] std::io::Error),
    #[error("sort range contains formulas")]
    SortOverFormulas,
}
