const WORD_BITS: usize = u64::BITS as usize;

#[derive(Clone, Debug, Default)]
pub struct Bitmap {
    words: Vec<u64>,
}

impl Bitmap {
    pub fn words(&self) -> &[u64] {
        &self.words
    }

    pub fn get(&self, index: usize) -> bool {
        self.words
            .get(index / WORD_BITS)
            .is_some_and(|word| word >> (index % WORD_BITS) & 1 == 1)
    }

    pub fn set(&mut self, index: usize, value: bool) {
        let word = index / WORD_BITS;
        let mask = 1u64 << (index % WORD_BITS);
        if value {
            if word >= self.words.len() {
                self.words.resize(word + 1, 0);
            }
            self.words[word] |= mask;
        } else if let Some(bits) = self.words.get_mut(word) {
            *bits &= !mask;
        }
    }

    pub fn count_ones(&self) -> usize {
        self.words
            .iter()
            .map(|word| word.count_ones() as usize)
            .sum()
    }

    pub(crate) fn with_capacity(bits: usize) -> Self {
        Self {
            words: Vec::with_capacity(bits.div_ceil(WORD_BITS)),
        }
    }

    pub(crate) fn from_words(words: Vec<u64>) -> Self {
        Self { words }
    }

    pub(crate) fn end(&self) -> usize {
        self.words
            .iter()
            .rposition(|&word| word != 0)
            .map_or(0, |last| {
                (last + 1) * WORD_BITS - self.words[last].leading_zeros() as usize
            })
    }

    pub(crate) fn truncate(&mut self, bits: usize) {
        self.words.truncate(bits.div_ceil(WORD_BITS));
        let used = bits % WORD_BITS;
        if used > 0
            && bits.div_ceil(WORD_BITS) == self.words.len()
            && let Some(last) = self.words.last_mut()
        {
            *last &= (1 << used) - 1;
        }
    }

    pub(crate) fn shrink(&mut self) {
        self.words.shrink_to_fit();
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.words.capacity() * size_of::<u64>()
    }
}

impl FromIterator<bool> for Bitmap {
    fn from_iter<I: IntoIterator<Item = bool>>(bits: I) -> Self {
        let mut bitmap = Self::default();
        for (index, bit) in bits.into_iter().enumerate() {
            bitmap.set(index, bit);
        }
        bitmap
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_can_be_set_and_cleared() {
        let mut bitmap = Bitmap::default();
        for index in [0, 63, 64, 200] {
            bitmap.set(index, true);
            assert!(bitmap.get(index));
        }
        assert_eq!((bitmap.count_ones(), bitmap.end()), (4, 201));
        bitmap.set(200, false);
        bitmap.set(9_000, false);
        assert!(!bitmap.get(200) && !bitmap.get(9_000));
        assert_eq!(bitmap.end(), 65);
    }

    #[test]
    fn truncate_drops_high_bits() {
        let mut bitmap = (0..130).map(|_| true).collect::<Bitmap>();
        bitmap.truncate(500);
        assert_eq!(bitmap.end(), 130);
        bitmap.truncate(65);
        assert_eq!((bitmap.end(), bitmap.count_ones()), (65, 65));
        bitmap.truncate(64);
        assert_eq!((bitmap.end(), bitmap.count_ones()), (64, 64));
        bitmap.truncate(0);
        assert_eq!(bitmap.end(), 0);
    }
}
