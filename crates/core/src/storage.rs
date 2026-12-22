use crate::spill::{Extent, SpillFile};
use crate::{Chunk, ChunkState, ChunkStats, CoreError, MemoryBudget};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError, Weak};

const EVICTION_SLACK: usize = 16;
const LOAD_QUEUE: usize = 256;
const MIN_REGISTRY_PRUNE: usize = 1_024;

pub struct Storage {
    budget: MemoryBudget,
    chunk_bytes: AtomicUsize,
    text_bytes: AtomicUsize,
    clock: AtomicU64,
    slots: Mutex<SlotRegistry>,
    eviction_buffer: Mutex<Vec<u8>>,
    spill: Arc<SpillFile>,
    loader: Mutex<Option<SyncSender<Weak<Slot>>>>,
}

#[derive(Default)]
struct SlotRegistry {
    slots: Vec<Weak<Slot>>,
    prune_at: usize,
}

impl Storage {
    pub fn new(budget: MemoryBudget) -> Arc<Self> {
        Self::with_spill_dir(budget, default_spill_dir())
    }

    pub fn with_spill_dir(budget: MemoryBudget, dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            budget,
            chunk_bytes: AtomicUsize::new(0),
            text_bytes: AtomicUsize::new(0),
            clock: AtomicU64::new(0),
            slots: Mutex::default(),
            eviction_buffer: Mutex::default(),
            spill: Arc::new(SpillFile::new(dir)),
            loader: Mutex::default(),
        })
    }

    pub fn budget(&self) -> &MemoryBudget {
        &self.budget
    }

    pub fn chunk_bytes(&self) -> usize {
        self.chunk_bytes.load(Ordering::Relaxed)
    }

    pub fn text_bytes(&self) -> usize {
        self.text_bytes.load(Ordering::Relaxed)
    }

    pub fn reserve(self: &Arc<Self>, bytes: usize) -> Result<Reservation, CoreError> {
        if bytes > self.budget.chunks {
            return Err(CoreError::OverBudget { needed: bytes });
        }
        let mut reservation = Reservation {
            storage: Arc::clone(self),
            bytes: 0,
        };
        reservation.resize(bytes);
        if self.chunk_bytes() > self.budget.chunks {
            self.evict(bytes)?;
        }
        Ok(reservation)
    }

    pub(crate) fn replace_text_bytes(&self, before: usize, after: usize) {
        self.text_bytes.fetch_add(after, Ordering::Relaxed);
        self.text_bytes.fetch_sub(before, Ordering::Relaxed);
    }

    fn evict(&self, needed: usize) -> Result<(), CoreError> {
        let mut buffer = lock(&self.eviction_buffer);
        let target = self.budget.chunks - self.budget.chunks / EVICTION_SLACK;
        let mut write_error = None;
        while self.chunk_bytes() > self.budget.chunks {
            let mut progressed = false;
            for (_, slot) in self.slots_by_age() {
                if self.chunk_bytes() <= target {
                    progressed = true;
                    break;
                }
                let Some(slot) = slot.upgrade() else {
                    continue;
                };
                match slot.evict(&mut buffer, write_error.is_none()) {
                    Ok(freed) => progressed |= freed,
                    Err(error) => write_error = Some(error),
                }
            }
            if !progressed && self.chunk_bytes() > self.budget.chunks {
                return Err(write_error.unwrap_or(CoreError::OverBudget { needed }));
            }
        }
        Ok(())
    }

    fn slots_by_age(&self) -> Vec<(u64, Weak<Slot>)> {
        let mut registry = lock(&self.slots);
        let mut ages = Vec::with_capacity(registry.slots.len());
        registry.slots.retain(|slot| {
            let age = slot
                .upgrade()
                .map(|slot| slot.last_used.load(Ordering::Relaxed));
            if let Some(age) = age {
                ages.push((age, Weak::clone(slot)));
            }
            age.is_some()
        });
        drop(registry);
        ages.sort_unstable_by_key(|&(age, _)| age);
        ages
    }

    fn register(&self, slot: &Arc<Slot>) {
        let mut registry = lock(&self.slots);
        if registry.slots.len() >= registry.prune_at {
            registry.slots.retain(|slot| slot.strong_count() > 0);
            registry.prune_at = (registry.slots.len() * 2).max(MIN_REGISTRY_PRUNE);
        }
        registry.slots.push(Arc::downgrade(slot));
    }

    fn queue_load(&self, slot: &Arc<Slot>) -> Result<bool, CoreError> {
        let mut loader = lock(&self.loader);
        let sender = match loader.take() {
            Some(sender) => sender,
            None => {
                let (sender, receiver) = sync_channel::<Weak<Slot>>(LOAD_QUEUE);
                std::thread::Builder::new()
                    .name("karxel-loader".to_owned())
                    .spawn(move || {
                        for slot in receiver {
                            if let Some(slot) = slot.upgrade() {
                                slot.finish_queued_load();
                            }
                        }
                    })?;
                sender
            }
        };
        let queued = sender.try_send(Arc::downgrade(slot)).is_ok();
        *loader = Some(sender);
        Ok(queued)
    }
}

pub struct Reservation {
    storage: Arc<Storage>,
    bytes: usize,
}

impl Reservation {
    fn resize(&mut self, bytes: usize) {
        let used = &self.storage.chunk_bytes;
        if bytes > self.bytes {
            used.fetch_add(bytes - self.bytes, Ordering::Relaxed);
        } else {
            used.fetch_sub(self.bytes - bytes, Ordering::Relaxed);
        }
        self.bytes = bytes;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.resize(0);
    }
}

pub(crate) struct Slot {
    storage: Arc<Storage>,
    last_used: AtomicU64,
    state: Mutex<SlotState>,
}

struct SlotState {
    resident: Option<Resident>,
    spilled: Option<Extent>,
    stats: Option<ChunkStats>,
    heap_bytes: usize,
    is_queued: bool,
    failure: Option<CoreError>,
}

struct Resident {
    chunk: Arc<Chunk>,
    reservation: Reservation,
}

impl Slot {
    pub(crate) fn new(storage: &Arc<Storage>, chunk: Chunk) -> Result<Arc<Self>, CoreError> {
        let heap_bytes = chunk.heap_bytes();
        let reservation = storage.reserve(heap_bytes)?;
        let slot = Arc::new(Self {
            storage: Arc::clone(storage),
            last_used: AtomicU64::new(0),
            state: Mutex::new(SlotState {
                resident: Some(Resident {
                    chunk: Arc::new(chunk),
                    reservation,
                }),
                spilled: None,
                stats: None,
                heap_bytes,
                is_queued: false,
                failure: None,
            }),
        });
        slot.touch();
        storage.register(&slot);
        Ok(slot)
    }

    pub(crate) fn load(&self) -> Result<Arc<Chunk>, CoreError> {
        self.touch();
        let needed = {
            let state = lock(&self.state);
            if let Some(resident) = &state.resident {
                return Ok(Arc::clone(&resident.chunk));
            }
            state.heap_bytes
        };
        let mut reservation = self.storage.reserve(needed)?;
        let mut state = lock(&self.state);
        if let Some(resident) = &state.resident {
            return Ok(Arc::clone(&resident.chunk));
        }
        let extent = state
            .spilled
            .as_ref()
            .ok_or_else(|| std::io::Error::from(ErrorKind::NotFound))?;
        let chunk = Arc::new(extent.read()?);
        state.heap_bytes = chunk.heap_bytes();
        reservation.resize(state.heap_bytes);
        state.resident = Some(Resident {
            chunk: Arc::clone(&chunk),
            reservation,
        });
        Ok(chunk)
    }

    pub(crate) fn poll(self: &Arc<Self>) -> Result<ChunkState, CoreError> {
        self.touch();
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return Ok(ChunkState::Loading),
        };
        if let Some(resident) = &state.resident {
            return Ok(ChunkState::Ready(Arc::clone(&resident.chunk)));
        }
        if let Some(failure) = state.failure.take() {
            return Err(failure);
        }
        if !state.is_queued {
            state.is_queued = self.storage.queue_load(self)?;
        }
        Ok(ChunkState::Loading)
    }

    pub(crate) fn stats(&self) -> ChunkStats {
        let chunk = {
            let state = lock(&self.state);
            match (&state.stats, &state.resident) {
                (Some(stats), _) => return *stats,
                (None, Some(resident)) => Arc::clone(&resident.chunk),
                (None, None) => return ChunkStats::default(),
            }
        };
        let stats = chunk.stats();
        lock(&self.state).stats = Some(stats);
        stats
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        lock(&self.state).heap_bytes
    }

    pub(crate) fn edit<T>(
        &self,
        change: impl FnOnce(&mut Chunk) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        let mut change = Some(change);
        loop {
            let pinned = self.load()?;
            let mut guard = lock(&self.state);
            drop(pinned);
            let state = &mut *guard;
            if let Some(resident) = &mut state.resident
                && let Some(change) = change.take()
            {
                state.stats = None;
                state.spilled = None;
                let result = change(Arc::make_mut(&mut resident.chunk));
                state.heap_bytes = resident.chunk.heap_bytes();
                resident.reservation.resize(state.heap_bytes);
                return result;
            }
        }
    }

    fn finish_queued_load(&self) {
        let result = self.load();
        let mut state = lock(&self.state);
        state.is_queued = false;
        state.failure = result.err();
    }

    fn evict(&self, buffer: &mut Vec<u8>, may_write: bool) -> Result<bool, CoreError> {
        let Ok(mut guard) = self.state.try_lock() else {
            return Ok(false);
        };
        let state = &mut *guard;
        let Some(resident) = &state.resident else {
            return Ok(false);
        };
        if Arc::strong_count(&resident.chunk) > 1 {
            return Ok(false);
        }
        if state.stats.is_none() {
            state.stats = Some(resident.chunk.stats());
        }
        if state.spilled.is_none() {
            if !may_write {
                return Ok(false);
            }
            state.spilled = Some(self.storage.spill.write(&resident.chunk, buffer)?);
        }
        state.resident = None;
        Ok(true)
    }

    fn touch(&self) {
        let now = self.storage.clock.fetch_add(1, Ordering::Relaxed);
        self.last_used.store(now, Ordering::Relaxed);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn default_spill_dir() -> PathBuf {
    let dir = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
    };
    let cache_dir = if cfg!(windows) {
        dir("LOCALAPPDATA")
    } else {
        dir("XDG_CACHE_HOME").or_else(|| dir("HOME").map(|home| home.join(".cache")))
    };
    dir("KARXEL_SPILL_DIR")
        .or_else(|| cache_dir.map(|cache| cache.join("karxel")))
        .unwrap_or_else(std::env::temp_dir)
}
