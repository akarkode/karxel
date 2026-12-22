use crate::TextId;
use crate::storage::Storage;
use hashbrown::{DefaultHashBuilder, HashTable};
use std::hash::BuildHasher;
use std::num::NonZeroU32;
use std::sync::Arc;

const SEGMENT_BITS: u32 = 12;
const SEGMENT_TEXTS: usize = 1 << SEGMENT_BITS;
const SEGMENT_BYTES: usize = 1 << 20;
const MAX_SEGMENTS: usize = (1 << (u32::BITS - SEGMENT_BITS)) - 1;

#[derive(Clone, Debug, Default)]
struct Segment {
    ends: Vec<u32>,
    bytes: String,
}

impl Segment {
    fn get(&self, index: usize) -> Option<&str> {
        let end = *self.ends.get(index)? as usize;
        let start = match index.checked_sub(1) {
            Some(previous) => self.ends[previous] as usize,
            None => 0,
        };
        self.bytes.get(start..end)
    }

    fn is_full(&self) -> bool {
        self.ends.len() == SEGMENT_TEXTS || self.bytes.len() >= SEGMENT_BYTES
    }

    fn heap_bytes(&self) -> usize {
        self.ends.capacity() * size_of::<u32>() + self.bytes.capacity()
    }

    fn shrink(&mut self) {
        self.ends.shrink_to_fit();
        self.bytes.shrink_to_fit();
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TextSegments {
    segments: Vec<Arc<Segment>>,
}

impl TextSegments {
    pub(crate) fn get(&self, id: TextId) -> &str {
        let position = id.0.get() - 1;
        self.segments
            .get((position >> SEGMENT_BITS) as usize)
            .and_then(|segment| segment.get(position as usize % SEGMENT_TEXTS))
            .unwrap_or_default()
    }
}

pub(crate) struct TextIndex {
    storage: Arc<Storage>,
    table: HashTable<TextId>,
    hasher: DefaultHashBuilder,
    sealed_bytes: usize,
    accounted: usize,
}

impl TextIndex {
    pub(crate) fn new(storage: Arc<Storage>) -> Self {
        Self {
            storage,
            table: HashTable::new(),
            hasher: DefaultHashBuilder::default(),
            sealed_bytes: 0,
            accounted: 0,
        }
    }

    pub(crate) fn hash(&self, text: &str) -> u64 {
        self.hasher.hash_one(text)
    }

    pub(crate) fn intern(&mut self, texts: &mut TextSegments, text: &str) -> Option<TextId> {
        let hash = self.hash(text);
        if let Some(&id) = self.table.find(hash, |&id| texts.get(id) == text) {
            return Some(id);
        }
        if !self.has_room(text) {
            return None;
        }
        let needs_segment = texts.segments.last().is_none_or(|tail| tail.is_full());
        if needs_segment {
            if texts.segments.len() == MAX_SEGMENTS {
                return None;
            }
            self.seal_tail(texts);
            texts.segments.push(Arc::default());
        }
        let segment_index = texts.segments.len() - 1;
        let tail = Arc::make_mut(texts.segments.last_mut()?);
        let end = u32::try_from(tail.bytes.len() + text.len()).ok()?;
        let position = segment_index * SEGMENT_TEXTS + tail.ends.len();
        let id = TextId(NonZeroU32::new(u32::try_from(position + 1).ok()?)?);
        tail.bytes.push_str(text);
        tail.ends.push(end);
        let tail_bytes = tail.heap_bytes();
        self.table
            .insert_unique(hash, id, |&id| self.hasher.hash_one(texts.get(id)));
        self.account(tail_bytes);
        Some(id)
    }

    fn seal_tail(&mut self, texts: &mut TextSegments) {
        if let Some(tail) = texts.segments.last_mut() {
            let tail = Arc::make_mut(tail);
            tail.shrink();
            self.sealed_bytes += tail.heap_bytes();
        }
    }

    fn has_room(&self, text: &str) -> bool {
        let rehash = if self.table.len() == self.table.capacity() {
            self.table.allocation_size() * 2
        } else {
            0
        };
        self.storage.text_bytes() + rehash + text.len() + size_of::<u32>()
            <= self.storage.budget().text_pool
    }

    fn account(&mut self, tail_bytes: usize) {
        let total = self.sealed_bytes + tail_bytes + self.table.allocation_size();
        self.storage.replace_text_bytes(self.accounted, total);
        self.accounted = total;
    }
}

impl Drop for TextIndex {
    fn drop(&mut self) {
        self.storage.replace_text_bytes(self.accounted, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemoryBudget;

    fn storage(text_pool: usize) -> Arc<Storage> {
        Storage::with_spill_dir(
            MemoryBudget {
                text_pool,
                ..MemoryBudget::DEFAULT
            },
            std::env::temp_dir(),
        )
    }

    #[test]
    fn repeated_text_shares_one_id() {
        let mut index = TextIndex::new(storage(1 << 20));
        let mut texts = TextSegments::default();
        let first = index.intern(&mut texts, "north").unwrap();
        let empty = index.intern(&mut texts, "").unwrap();
        assert_eq!(index.intern(&mut texts, "north"), Some(first));
        assert_ne!(first, empty);
        assert_eq!((texts.get(first), texts.get(empty)), ("north", ""));
    }

    #[test]
    fn ids_stay_valid_across_segments_and_snapshots() {
        let mut index = TextIndex::new(storage(64 << 20));
        let mut texts = TextSegments::default();
        let mut ids = Vec::new();
        let mut snapshot = TextSegments::default();
        for number in 0..3 * SEGMENT_TEXTS {
            if number == SEGMENT_TEXTS + 7 {
                snapshot = texts.clone();
            }
            ids.push(index.intern(&mut texts, &number.to_string()).unwrap());
        }
        for (number, &id) in ids.iter().enumerate() {
            assert_eq!(texts.get(id), number.to_string());
        }
        assert_eq!(snapshot.get(ids[SEGMENT_TEXTS + 6]), "4102");
        assert_eq!(snapshot.get(ids[SEGMENT_TEXTS + 7]), "");
        let large = "x".repeat(SEGMENT_BYTES + 1);
        let large_id = index.intern(&mut texts, &large).unwrap();
        let next_id = index.intern(&mut texts, "next").unwrap();
        assert_eq!(texts.get(large_id), large);
        assert_eq!(texts.get(next_id), "next");
    }

    #[test]
    fn full_pool_refuses_new_text_and_releases_its_budget() {
        let storage = storage(64 << 10);
        let mut index = TextIndex::new(Arc::clone(&storage));
        let mut texts = TextSegments::default();
        let first = index.intern(&mut texts, "first").unwrap();
        let refused = (0..100_000).find(|number| {
            index
                .intern(&mut texts, &format!("text number {number}"))
                .is_none()
        });
        assert!(refused.is_some_and(|number| number > 500));
        assert!(storage.text_bytes() <= 96 << 10);
        assert_eq!(index.intern(&mut texts, "first"), Some(first));
        drop(index);
        assert_eq!(storage.text_bytes(), 0);
    }
}
