#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryBudget {
    pub chunks: usize,
    pub text_pool: usize,
    pub history: usize,
    pub formulas: usize,
    pub io: usize,
}

impl MemoryBudget {
    pub const DEFAULT: Self = Self {
        chunks: 2048 << 20,
        text_pool: 768 << 20,
        history: 256 << 20,
        formulas: 128 << 20,
        io: 256 << 20,
    };
}
