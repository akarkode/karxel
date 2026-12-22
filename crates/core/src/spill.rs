use crate::{Bitmap, CellKind, Chunk, TextId};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, ErrorKind};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

const NUMBER: u8 = 0;
const TEXT: u8 = 1;
const INLINE_TEXT: u8 = 2;
const BOOL: u8 = 3;
const MIXED: u8 = 4;

pub(crate) struct SpillFile {
    dir: PathBuf,
    file: OnceLock<File>,
    space: Mutex<FreeSpace>,
}

impl SpillFile {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            file: OnceLock::new(),
            space: Mutex::default(),
        }
    }

    pub(crate) fn write(
        self: &Arc<Self>,
        chunk: &Chunk,
        buffer: &mut Vec<u8>,
    ) -> io::Result<Extent> {
        encode(chunk, buffer);
        let extent = Extent {
            offset: self.space().allocate(buffer.len() as u64),
            len: buffer.len(),
            owner: Arc::clone(self),
        };
        write_all_at(self.open()?, buffer, extent.offset)?;
        Ok(extent)
    }

    fn open(&self) -> io::Result<&File> {
        if let Some(file) = self.file.get() {
            return Ok(file);
        }
        std::fs::create_dir_all(&self.dir)?;
        let file = tempfile::tempfile_in(&self.dir)?;
        Ok(self.file.get_or_init(|| file))
    }

    fn space(&self) -> std::sync::MutexGuard<'_, FreeSpace> {
        self.space.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct Extent {
    owner: Arc<SpillFile>,
    offset: u64,
    len: usize,
}

impl Extent {
    pub(crate) fn read(&self) -> io::Result<Chunk> {
        let mut buffer = vec![0; self.len];
        read_exact_at(self.owner.open()?, &mut buffer, self.offset)?;
        decode(&buffer).ok_or_else(|| io::Error::from(ErrorKind::InvalidData))
    }
}

impl Drop for Extent {
    fn drop(&mut self) {
        self.owner.space().release(self.offset, self.len as u64);
    }
}

#[derive(Default)]
struct FreeSpace {
    gaps: BTreeMap<u64, u64>,
    end: u64,
}

impl FreeSpace {
    fn allocate(&mut self, len: u64) -> u64 {
        let gap = self
            .gaps
            .iter()
            .find(|&(_, &size)| size >= len)
            .map(|(&offset, &size)| (offset, size));
        let Some((offset, size)) = gap else {
            let offset = self.end;
            self.end += len;
            return offset;
        };
        self.gaps.remove(&offset);
        if size > len {
            self.gaps.insert(offset + len, size - len);
        }
        offset
    }

    fn release(&mut self, mut offset: u64, mut len: u64) {
        if let Some(following) = self.gaps.remove(&(offset + len)) {
            len += following;
        }
        if let Some((&previous, &size)) = self.gaps.range(..offset).next_back()
            && previous + size == offset
        {
            self.gaps.remove(&previous);
            offset = previous;
            len += size;
        }
        if offset + len == self.end {
            self.end = offset;
        } else if len > 0 {
            self.gaps.insert(offset, len);
        }
    }
}

#[cfg(unix)]
fn write_all_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, bytes, offset)
}

#[cfg(unix)]
fn read_exact_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, bytes, offset)
}

#[cfg(windows)]
fn write_all_at(file: &File, mut bytes: &[u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let written = std::os::windows::fs::FileExt::seek_write(file, bytes, offset)?;
        if written == 0 {
            return Err(ErrorKind::WriteZero.into());
        }
        bytes = &bytes[written..];
        offset += written as u64;
    }
    Ok(())
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut bytes: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let read = std::os::windows::fs::FileExt::seek_read(file, bytes, offset)?;
        if read == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        bytes = &mut bytes[read..];
        offset += read as u64;
    }
    Ok(())
}

fn encode(chunk: &Chunk, out: &mut Vec<u8>) {
    out.clear();
    match chunk {
        Chunk::Number { values, present } => {
            out.push(NUMBER);
            put(out, values, |value| value.to_le_bytes());
            put(out, present.words(), |word| word.to_le_bytes());
        }
        Chunk::Text { ids } => {
            out.push(TEXT);
            put(out, ids, |id| {
                id.map_or(0, |TextId(number)| number.get()).to_le_bytes()
            });
        }
        Chunk::InlineText { ends, bytes } => {
            out.push(INLINE_TEXT);
            put(out, ends, |end| end.to_le_bytes());
            put_bytes(out, bytes.as_bytes());
        }
        Chunk::Bool { values, present } => {
            out.push(BOOL);
            put(out, values.words(), |word| word.to_le_bytes());
            put(out, present.words(), |word| word.to_le_bytes());
        }
        Chunk::Mixed {
            kinds,
            payloads,
            bytes,
        } => {
            out.push(MIXED);
            put(out, kinds, |&kind| [kind as u8]);
            put(out, payloads, |payload| payload.to_le_bytes());
            put_bytes(out, bytes.as_bytes());
        }
    }
}

fn put<T, const N: usize>(out: &mut Vec<u8>, items: &[T], bytes: impl Fn(&T) -> [u8; N]) {
    out.extend_from_slice(&(items.len() as u64).to_le_bytes());
    out.reserve(items.len() * N);
    for item in items {
        out.extend_from_slice(&bytes(item));
    }
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn decode(bytes: &[u8]) -> Option<Chunk> {
    let (&tag, mut rest) = bytes.split_first()?;
    let rest = &mut rest;
    Some(match tag {
        NUMBER => Chunk::Number {
            values: take(rest, f64::from_le_bytes)?,
            present: Bitmap::from_words(take(rest, u64::from_le_bytes)?),
        },
        TEXT => Chunk::Text {
            ids: take(rest, |id| {
                NonZeroU32::new(u32::from_le_bytes(id)).map(TextId)
            })?,
        },
        INLINE_TEXT => Chunk::InlineText {
            ends: take(rest, u32::from_le_bytes)?,
            bytes: take_text(rest)?,
        },
        BOOL => Chunk::Bool {
            values: Bitmap::from_words(take(rest, u64::from_le_bytes)?),
            present: Bitmap::from_words(take(rest, u64::from_le_bytes)?),
        },
        MIXED => Chunk::Mixed {
            kinds: take_slice(rest, 1)?
                .iter()
                .map(|&code| CellKind::from_code(code))
                .collect::<Option<_>>()?,
            payloads: take(rest, u64::from_le_bytes)?,
            bytes: take_text(rest)?,
        },
        _ => return None,
    })
}

fn take_slice<'a>(rest: &mut &'a [u8], item_bytes: usize) -> Option<&'a [u8]> {
    let (len, tail) = rest.split_first_chunk()?;
    let len = usize::try_from(u64::from_le_bytes(*len)).ok()?;
    let (taken, tail) = tail.split_at_checked(len.checked_mul(item_bytes)?)?;
    *rest = tail;
    Some(taken)
}

fn take<T, const N: usize>(rest: &mut &[u8], item: impl Fn([u8; N]) -> T) -> Option<Vec<T>> {
    let (items, _) = take_slice(rest, N)?.as_chunks::<N>();
    Some(items.iter().map(|&bytes| item(bytes)).collect())
}

fn take_text(rest: &mut &[u8]) -> Option<String> {
    Some(std::str::from_utf8(take_slice(rest, 1)?).ok()?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CellError, CellValue};

    fn samples() -> Vec<Chunk> {
        vec![
            Chunk::from_values([
                CellValue::Number(1.5),
                CellValue::Empty,
                CellValue::Number(-0.0),
            ])
            .unwrap(),
            Chunk::from_values([CellValue::Text("é"), CellValue::Text("two")]).unwrap(),
            Chunk::from_values([CellValue::Bool(true), CellValue::Bool(false)]).unwrap(),
            Chunk::from_values([
                CellValue::Text(""),
                CellValue::Number(4.0),
                CellValue::Error(CellError::NotAvailable),
            ])
            .unwrap(),
            Chunk::Text {
                ids: vec![None, NonZeroU32::new(7).map(TextId)],
            },
        ]
    }

    #[test]
    fn chunks_survive_a_trip_to_disk() {
        let file = Arc::new(SpillFile::new(std::env::temp_dir()));
        let mut buffer = Vec::new();
        let extents = samples()
            .iter()
            .map(|chunk| file.write(chunk, &mut buffer).unwrap())
            .collect::<Vec<_>>();
        for (chunk, extent) in samples().iter().zip(&extents) {
            assert_eq!(
                format!("{chunk:?}"),
                format!("{:?}", extent.read().unwrap())
            );
        }
        drop(extents);
        assert_eq!(file.space().end, 0);
        assert!(file.space().gaps.is_empty());
    }

    #[test]
    fn damaged_bytes_are_rejected() {
        let mut buffer = Vec::new();
        for chunk in samples() {
            encode(&chunk, &mut buffer);
            for len in 0..buffer.len() {
                assert!(decode(&buffer[..len]).is_none());
            }
        }
        assert!(decode(&[9]).is_none());
        assert!(decode(&[NUMBER, 255, 255, 255, 255, 255, 255, 255, 255]).is_none());
    }

    #[test]
    fn freed_space_is_reused_and_merged() {
        let mut space = FreeSpace::default();
        let offsets = [10, 20, 30].map(|len| space.allocate(len));
        assert_eq!(offsets, [0, 10, 30]);
        space.release(0, 10);
        space.release(10, 20);
        assert_eq!(space.allocate(25), 0);
        assert_eq!(space.allocate(5), 25);
        space.release(30, 30);
        assert_eq!(space.end, 30);
    }

    #[test]
    fn failed_write_returns_its_space() {
        let source = tempfile::NamedTempFile::new().unwrap();
        let file = Arc::new(SpillFile::new(std::env::temp_dir()));
        file.file.set(File::open(source.path()).unwrap()).unwrap();
        assert!(file.write(&samples()[0], &mut Vec::new()).is_err());
        assert_eq!(file.space().end, 0);
    }
}
