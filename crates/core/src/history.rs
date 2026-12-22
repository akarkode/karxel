use std::collections::VecDeque;

#[derive(Debug)]
pub struct History<C> {
    done: VecDeque<Entry<C>>,
    undone: Vec<Entry<C>>,
    used: usize,
    limit: usize,
}

#[derive(Debug)]
struct Entry<C> {
    change: C,
    bytes: usize,
}

impl<C> History<C> {
    pub fn new(limit: usize) -> Self {
        Self {
            done: VecDeque::new(),
            undone: Vec::new(),
            used: 0,
            limit,
        }
    }

    pub fn heap_bytes(&self) -> usize {
        self.used
    }

    pub fn record(&mut self, change: C, bytes: usize) {
        self.used -= self
            .undone
            .drain(..)
            .map(|entry| entry.bytes)
            .sum::<usize>();
        self.used += bytes;
        self.done.push_back(Entry { change, bytes });
        self.drop_oldest();
    }

    pub fn undo<E>(&mut self, revert: impl FnOnce(&C) -> Result<(C, usize), E>) -> Result<bool, E> {
        let Some(entry) = self.done.back() else {
            return Ok(false);
        };
        let (change, bytes) = revert(&entry.change)?;
        self.used = self.used - entry.bytes + bytes;
        self.done.pop_back();
        self.undone.push(Entry { change, bytes });
        Ok(true)
    }

    pub fn redo<E>(&mut self, revert: impl FnOnce(&C) -> Result<(C, usize), E>) -> Result<bool, E> {
        let Some(entry) = self.undone.last() else {
            return Ok(false);
        };
        let (change, bytes) = revert(&entry.change)?;
        self.used = self.used - entry.bytes + bytes;
        self.undone.pop();
        self.done.push_back(Entry { change, bytes });
        self.drop_oldest();
        Ok(true)
    }

    fn drop_oldest(&mut self) {
        while self.used > self.limit
            && let Some(entry) = self.done.pop_front()
        {
            self.used -= entry.bytes;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    fn swap(value: &mut i32) -> impl FnOnce(&i32) -> Result<(i32, usize), Infallible> + '_ {
        |previous| Ok((std::mem::replace(value, *previous), 10))
    }

    #[test]
    fn undo_and_redo_walk_the_same_states() {
        let mut history = History::new(1_000);
        let mut value = 0;
        for next in 1..=3 {
            history.record(std::mem::replace(&mut value, next), 10);
        }
        assert_eq!(history.undo(swap(&mut value)), Ok(true));
        assert_eq!(history.undo(swap(&mut value)), Ok(true));
        assert_eq!(value, 1);
        assert_eq!(history.redo(swap(&mut value)), Ok(true));
        assert_eq!(value, 2);
        history.record(std::mem::replace(&mut value, 9), 10);
        assert_eq!(history.redo(swap(&mut value)), Ok(false));
        assert_eq!(history.heap_bytes(), 30);
    }

    #[test]
    fn oldest_entries_leave_first() {
        let mut history = History::new(25);
        let mut value = 0;
        for next in 1..=5 {
            history.record(std::mem::replace(&mut value, next), 10);
        }
        while history.undo(swap(&mut value)) == Ok(true) {}
        assert_eq!(value, 3);
        history.record(value, 26);
        assert_eq!(history.heap_bytes(), 0);
    }

    #[test]
    fn failed_revert_keeps_the_entry() {
        let mut history = History::new(100);
        history.record(1, 10);
        assert_eq!(history.undo(|_| Err("disk")), Err("disk"));
        assert_eq!(history.undo(|&n| Ok::<_, &str>((n, 10))), Ok(true));
    }
}
