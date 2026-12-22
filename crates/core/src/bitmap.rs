#[derive(Clone, Debug, Default)]
pub struct Bitmap {
    words: Vec<u64>,
}

impl Bitmap {
    pub fn words(&self) -> &[u64] {
        &self.words
    }
}
