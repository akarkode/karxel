use crate::{Bitmap, CellKind, TextId};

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
