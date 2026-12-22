# karxel plan

Goal: a small native spreadsheet for Linux, then Windows, that loads, scrolls, sorts, filters and calculates 10M+ rows within 4 GB of RAM. Excel stops at 1,048,576 rows by 16,384 columns [1].

Labels: FACT has a source number or was read in the crate source. MEASURED was run on the dev machine (8 threads, 30 GB RAM). TARGET is a goal nobody has measured yet.

## MVP scope

| Area | In | Out for now |
|---|---|---|
| Types | number, text, bool, error, empty; date format per column | rich text, currency, cell styles |
| Grid | arrows, Ctrl+arrow, PgUp/PgDn, Home/End, Shift select, Enter/Tab, F2, Esc, Delete, column and row resize | merged cells, frozen panes, charts |
| Formulas | `+ - * / ^ & = <> < <= > >=`, `SUM AVG MIN MAX COUNT IF`, `A1 $A1 A$1 $A$1`, ranges, whole columns | array formulas, other functions, cross-sheet references |
| Editing | copy, cut, paste, undo, redo | insert or delete rows and columns |
| Data | sort, filter | pivot |
| Files | `.csv`, `.xlsx` read and write | `.xls`, `.xlsb`, `.ods`, macros |

Excel calls the function `AVERAGE` [2]. karxel accepts both names and always writes `AVERAGE` to xlsx.

Unsupported xlsx formulas keep their cached value and are counted in `ImportReport`. The UI warns before saving over such a file.

## Stack

Versions checked on crates.io on 2026-12-22. OSV lists no open advisory for any of them [3]. Each milestone adds its own rows to `[workspace.dependencies]`, because Cargo warns about unused ones.

| Crate | Version | Used in | Why |
|---|---|---|---|
| rayon | 1.12.0 | core, formula | parallel scans and sort |
| hashbrown | 0.17.2 | core, formula | `HashTable` stores only a `u32` per interned string |
| thiserror | 2.0.21 | core, formula, io | typed errors |
| csv | 1.4.0 | io | parses each chunk into reused `ByteRecord` buffers |
| memchr | 2.8.4 | io | finds record boundaries |
| calamine | 0.40.0 | io | streams cells, returns shared formulas unexpanded |
| zip | 9.10.0 | io | checks an xlsx before calamine opens it |
| rust_xlsxwriter | 0.107.0, `streaming` | io | writes rows straight to the output, no temp file |
| tempfile | 3.27.0 | core, io | spill file, and save to temp file then rename |
| tikv-jemallocator | 0.8.0 | ui on Linux, core tests | returns freed chunks to the OS at once; sorting 10M x 40 numbers after a one-thread load peaked at 2,236 MiB, against 3,308 MiB with glibc (MEASURED) |
| eframe | 0.38.1, `glow`, no defaults | ui | window, input, clipboard, painter |
| rfd | 0.18.0 | ui | native file dialogs |
| proptest, criterion | 1.12.0, 0.8.2 | dev | model tests, benchmarks |

Minimum Rust is 1.95, set by eframe.

Rejected:

- arrow, polars: columnar, but built for immutable batches. We need cheap single-cell edits.
- lasso, string-interner: a background snapshot would have to copy the pool. Ours shares frozen segments.
- egui_table, egui_extras, `ScrollArea::show_rows`: row offsets are `f32` (FACT, crate source). At row 10M and 20 px per row, the smallest scroll step is 16 px. We draw our own grid.
- wgpu renderer: a minimal window builds to 14.2 MB against 9.1 MB with glow (MEASURED, thin LTO, stripped).
- slint: GPL, royalty-free or commercial licence. iced, gpui: no benefit once the grid is hand-drawn.
- memmap2: needs `unsafe`, and a file truncated by another process kills the app with SIGBUS. CSV workers and the spill file use plain reads at an offset.

## Architecture

```text
core  <- formula <- ui
core  <- io      <- ui
```

`formula` and `io` never import each other. They meet through `ImportSink` and `ExportSource` in `core`.

Packages are `karxel-core`, `karxel-formula`, `karxel-io` and `karxel` (the binary, in `crates/ui`). A package named `core` would shadow Rust's own `core`.

### Storage

- A column is a list of chunk slots, 65,536 rows per chunk. A slot is empty, in memory (`Arc<Chunk>`) or spilled to disk.
- Vectors in a chunk grow only to the last used row, so small sheets stay small.
- A chunk is `Number`, `Text`, `InlineText`, `Bool` or `Mixed`. Writing a different type converts that chunk only.
- Snapshots share slots, so spilling a chunk frees it for all of them. Save, sort and calculation run on such a snapshot without locks. An edit during a save copies one chunk.
- Each chunk caches sum, min, max and count. After one edit, `SUM` over 10M rows rescans one chunk.
- Text pool: append-only segments, `u32` ids, hashbrown's seeded hasher. Unused strings are dropped on reload.
- `Text` chunks hold pool ids. `InlineText` and `Mixed` chunks hold their own bytes, so their text can spill too. A batch becomes `InlineText` when over half its strings are distinct or the pool is full.

Calculated size for 10M rows (153 chunks, excluding text bytes):

| Column | MB |
|---|---|
| Number | 81.5 |
| Text | 40.1 |
| Bool | 2.5 |
| Mixed | 90.2 |
| 5 number + 5 text | 607.9 |

### Memory budget

Peak RSS stays at or below 4 GB (4,096 MiB). TARGET: at most about 2 to 3 GB for typical files. `MemoryBudget::DEFAULT` holds the enforced parts.

| Crate | Part | MiB | When full |
|---|---|---|---|
| `core` | chunks, including cached formula results | 2,048 | spill the least recently used |
| `core` | text pool | 768 | new batches become `InlineText` |
| `core` | undo | 256 | drop the oldest entry |
| `formula` | runs, templates, graph | 128 | return `OverBudget` |
| `io` | import and export buffers | 256 | block the reader |
| `ui` | window, fonts, visible cells | 128 | not enforced, checked by RSS tests |
| all | code, stacks, allocator overhead | 512 | not enforced, checked by RSS tests |
| | Total | 4,096 | |

### Spill to disk

When chunks pass 2,048 MiB, the least recently used ones go to a temporary file and are read back on access.

- No `mmap`: it needs `unsafe`, which the workspace forbids, and mapped pages count towards RSS while loaded. Plain reads at an offset let the chunk budget decide what stays in memory.
- The spill file is an unnamed `tempfile` in the user cache directory, or `KARXEL_SPILL_DIR`. The OS removes it when the app exits or crashes. It avoids `/tmp`, which is often held in RAM (tmpfs on the dev machine).
- Spilled data is not encrypted.
- An unchanged chunk is written once. Chunk stats stay in memory, so `SUM` over whole spilled chunks reads nothing from disk.
- Workers call `load_chunk`, which waits for the disk. The UI calls `poll_chunk`, which returns `Loading` and queues the read, and paints a placeholder.
- A full disk returns `CoreError::Spill` and keeps the chunk in memory.
- Sort moves one column at a time. A column larger than the chunk budget returns `OverBudget`.

### Formulas

- A formula filled down 10M rows is one `FormulaRun` plus one template with relative references. Nothing is stored per cell except the result.
- The dependency graph links runs to ranges. A dirty range maps to the exact dirty rows of each dependent run.
- A run that reads its own column, such as a running total, is evaluated in row order. A cycle gives `CellError::Cycle`.
- Aggregates compute per chunk in parallel, then combine in chunk order, so the result does not depend on thread count.
- Large recalculations run on a worker. `Engine::poll` installs finished chunks and drops results from an older revision.

### Undo

Small edits store cells. Large edits keep the old chunk slots, which can spill. Sort stores the row permutation (40 MB at 10M rows). The oldest entries go first when the budget is full.

### Untrusted files

- CSV text starting with `=` stays text and is never evaluated.
- CSV values become numbers only if that loses nothing. Leading zeros and more than 15 significant digits stay text; Excel truncates past 15 [4].
- calamine loads the whole shared string table into memory and opens the zip with header checks off (FACT, crate source). Before calling it, `io` opens the file with `enforce_header_consistency(true)` and applies `ImportLimits`. It also calls `reserve_memory` for the string table, which shrinks the chunk budget until the import ends. ASSUMPTION: the table needs 3x its XML size and is limited to 384 MB of XML; M3 measures this. The header check is off by default in zip and relates to CVE-2026-115905, fixed in 9.0.5 [5].
- Only the xlsx reader is called. The `.xls`, `.xlsb` and `.ods` parsers had denial-of-service advisories, fixed in calamine 0.39.0 [6].
- Every row and column is checked against `MAX_ROWS` and `MAX_COLS`.

## Interfaces

These compile and pass clippy as written. M1 step 1 commits them unchanged. Later changes need their own `refactor(core)` commit before dependent work continues.

### core

```rust
use std::num::NonZeroU32;
use std::sync::Arc;

pub const CHUNK_ROWS: usize = 65_536;
pub const MAX_ROWS: u32 = 134_217_728;
pub const MAX_COLS: u16 = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SheetId(pub u16);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextId(pub NonZeroU32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CellRef {
    pub row: u32,
    pub col: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CellRange {
    pub start: CellRef,
    pub end: CellRef,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellError {
    Div0,
    Value,
    Ref,
    Name,
    Num,
    NotAvailable,
    Cycle,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CellValue<'a> {
    Empty,
    Number(f64),
    Bool(bool),
    Text(&'a str),
    Error(CellError),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NumberFormat {
    #[default]
    General,
    Date,
    DateTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CellKind {
    Empty,
    Number,
    Bool,
    Text,
    Error,
}

#[derive(Clone, Debug, Default)]
pub struct Bitmap {
    words: Vec<u64>,
}

impl Bitmap {
    pub fn words(&self) -> &[u64] {
        &self.words
    }
}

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

#[derive(Clone, Debug)]
pub enum ChunkState {
    Empty,
    Ready(Arc<Chunk>),
    Loading,
}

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

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChunkStats {
    pub sum: f64,
    pub min: f64,
    pub max: f64,
    pub numbers: u32,
}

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

pub trait SheetRead: Send + Sync {
    fn row_count(&self) -> u32;
    fn col_count(&self) -> u16;
    fn poll_chunk(&self, col: u16, index: u32) -> Result<ChunkState, CoreError>;
    fn load_chunk(&self, col: u16, index: u32) -> Result<Option<Arc<Chunk>>, CoreError>;
    fn value_in<'a>(&'a self, chunk: &'a Chunk, row_in_chunk: usize) -> CellValue<'a>;
    fn stats(&self, col: u16, index: u32) -> ChunkStats;
    fn text(&self, id: TextId) -> &str;
    fn number_format(&self, col: u16) -> NumberFormat;
}

pub struct RowBatch {
    pub first_row: u32,
    pub columns: Vec<Option<Chunk>>,
    pub texts: Vec<Box<str>>,
}

#[derive(Clone, Copy, Debug)]
pub enum FormulaText<'a> {
    Single(&'a str),
    SharedAnchor { group: u32, text: &'a str },
    SharedMember { group: u32 },
}

pub trait ImportSink: Send {
    fn reserve_memory(&mut self, bytes: usize) -> Result<(), CoreError>;
    fn add_sheet(&mut self, name: &str) -> Result<SheetId, CoreError>;
    fn append(&mut self, sheet: SheetId, batch: RowBatch) -> Result<(), CoreError>;
    fn formula(
        &mut self,
        sheet: SheetId,
        at: CellRef,
        text: FormulaText<'_>,
    ) -> Result<(), CoreError>;
    fn set_number_format(
        &mut self,
        sheet: SheetId,
        col: u16,
        format: NumberFormat,
    ) -> Result<(), CoreError>;
}

pub trait ExportSource: Send + Sync {
    fn sheets(&self) -> &[SheetId];
    fn sheet_name(&self, sheet: SheetId) -> Result<&str, CoreError>;
    fn sheet(&self, sheet: SheetId) -> Result<&dyn SheetRead, CoreError>;
    fn formula_at(&self, sheet: SheetId, at: CellRef) -> Option<String>;
}

pub trait Progress: Send + Sync {
    fn advance(&self, bytes_done: u64, bytes_total: u64);
    fn is_cancelled(&self) -> bool;
}

pub type SharedExport = Arc<dyn ExportSource>;
```

### formula

```rust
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
```

### io

```rust
use karxel_core::{CoreError, ExportSource, ImportSink, Progress};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportLimits {
    pub max_unpacked_bytes: u64,
    pub max_shared_strings_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub rows: u64,
    pub cells: u64,
    pub kept_as_text: u64,
    pub unsupported_formulas: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportReport {
    pub sheets_written: u32,
    pub rows: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum IoError {
    #[error(transparent)]
    File(#[from] std::io::Error),
    #[error("malformed {format} at row {row}: {detail}")]
    Malformed {
        format: &'static str,
        row: u64,
        detail: String,
    },
    #[error("{part} exceeds the {limit} byte limit")]
    TooLarge { part: String, limit: u64 },
    #[error("cancelled")]
    Cancelled,
    #[error(transparent)]
    Core(#[from] CoreError),
}

pub trait Importer {
    fn import(
        &self,
        path: &Path,
        sink: &mut dyn ImportSink,
        progress: &dyn Progress,
    ) -> Result<ImportReport, IoError>;
}

pub trait Exporter {
    fn export(
        &self,
        source: &dyn ExportSource,
        path: &Path,
        progress: &dyn Progress,
    ) -> Result<ExportReport, IoError>;
}
```

`CsvImporter`, `XlsxImporter`, `CsvExporter` and `XlsxExporter` implement the io traits. `Workbook` in `formula` implements `Engine`, `ImportSink` and `ExportSource`. `ui` holds a `Box<dyn Engine>` and can start against a fake one.

## Milestones

A milestone is done when its checks pass along with `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`. Performance targets are for release builds. Peak RSS is `VmHWM` from `/proc/self/status` on Linux and `PeakWorkingSetSize` on Windows, with each case in its own process.

### M1 core

1. Commit the interfaces and crate dependencies.
2. `Bitmap`, `Chunk`, type conversion, `ChunkStats`.
3. Text pool with shared segments.
4. `Sheet` with edits, bulk append and snapshots.
5. Chunk budget, eviction and spill file.
6. Sort by permutation, filter to a row list, undo history.

Checks:
- proptest compares `Sheet` with a `BTreeMap` model over random edits, undo and redo.
- The same test passes with a 16 MB chunk budget, which forces spilling.
- An edit after a snapshot does not change the snapshot.
- Required: 10M rows x 40 number columns (3.3 GB raw) loads, sorts and reads back correctly with peak RSS at or below 4 GB. If the allocator holds on to freed chunks, change the allocator.
- A failed spill write loses no data.
- TARGET: 10M rows, 5 number + 5 low-cardinality text columns, under 700 MB RSS.
- TARGET: `SUM` over 10M numbers under 50 ms cold and 1 ms after one edit.
- TARGET: sort 10M numbers under 2 s.

Sort returns `SortOverFormulas` if the range contains formulas.

### M2 formula

1. Lexer and Pratt parser on `&str`, nesting capped at 64.
2. Templates, reference shifting for paste and fill, formula text output.
3. Evaluator for operators and the six functions.
4. Run graph, dirty ranges, cycle detection.
5. `Workbook`: edits, undo, background recalculation.

Checks:
- A table of formulas and expected results, including error propagation and text or bools inside ranges.
- proptest: incremental recalculation equals full recalculation; parse then print then parse gives the same tree.
- Fuzzed input never panics.
- TARGET: 10M filled-down `=A1*2` in under 1 s and under 100 MB on top of the inputs.
- TARGET: editing one input of that column recalculates in under 1 ms.

### M3 io

1. CSV import: one thread finds record boundaries with quote state, workers parse 65,536-row batches, batches append in order through a bounded channel.
2. CSV export.
3. xlsx import with the checks above, `next_cell_with_formula_metadata`, dates and shared formulas.
4. xlsx export with `add_worksheet_with_streaming`.

Checks:
- Round trips keep values, formulas, dates, `00123` and 16-digit ids.
- Quoted newlines and CRLF across batch boundaries, BOM, invalid UTF-8, uneven rows.
- Crafted xlsx files: false sizes, huge string table, out-of-range row, mismatched headers. Each returns an error with memory under the limit.
- Cancel leaves no partial file. Save never damages the existing file.
- Required: peak RSS at or below 4 GB for importing and exporting a CSV larger than 4 GB, and for importing and exporting 10M rows x 5 columns as xlsx (10 sheets).
- TARGET: 10M x 5 CSV loads in under 10 s, with peak memory at most 1.3x the final sheet.

xlsx cannot hold more than 1,048,576 rows per sheet, and rust_xlsxwriter enforces it (FACT, crate source). Longer sheets are split, so 10M rows become 10 sheets. Split sheets contain values only, because references past the limit are invalid. The UI says so before saving and suggests CSV.

### M4 ui

1. Window, and a grid drawn with `Painter` for visible cells only.
2. Scroll position stored as row number plus pixel offset, with `f64` for the scrollbar. Resized rows live in a sorted list with running totals.
3. Selection, keyboard, cell editor, formula bar, resize.
4. Clipboard: cells as a snapshot inside karxel, TSV for other apps up to 64 MB.
5. Open, save, sort, filter, progress, cancel, error messages.

Checks:
- Unit tests for row and pixel mapping at rows 0, 1M, 10M and `MAX_ROWS - 1`.
- Every shortcut has a test against a fake `Engine`.
- No UI-thread work grows with row count or waits for the disk.
- TARGET: under 8 ms CPU per frame at 10M rows, window in under 300 ms, under 100 MB RSS when empty.

### M5 release

1. `karxel-bench` example that generates data and prints RSS and timings; results go in `BENCHMARKS.md`.
2. GitHub Actions on Linux and Windows: fmt, clippy, test, `cargo audit`, and a check that `.rs` files contain no comments.
3. Release build for both systems, uploaded with `gh release create` on a tag.
4. README with limits and measured numbers.

Checks: every TARGET above is measured and either met or changed with a reason. The 4 GB limit is not negotiable and is tested in CI by capping the process with a cgroup on Linux.

## Working in parallel

M1 comes first. M2, M3 and M4 can then run at the same time in separate git worktrees.

| Agent | Writes only in |
|---|---|
| M1 | `crates/core` |
| M2 | `crates/formula` |
| M3 | `crates/io` |
| M4 | `crates/ui` |

- The coordinator owns the root `Cargo.toml`, `Cargo.lock`, `PLAN.md` and any `core` change after M1.
- M3 tests against an in-memory `ImportSink`, M4 against a fake `Engine`.
- Merge order: M2, M3, M4. M4 connects the real parts last.

## Rust conventions

From actionbook/rust-skills at commit `5c40d3a` (coding-guidelines, m06, m07, m10, m11, m15):

- Newtypes for ids, no `get_` prefix, private fields where there are invariants.
- `thiserror` enums in libraries, `?` throughout. Clippy denies `unwrap`, `expect`, `panic` and `todo` outside tests.
- rayon for CPU work, bounded channels between stages, no async.
- Measure in release mode before optimising.

`CLAUDE.md` wins where the two differ: no doc comments and no `SAFETY` comments. `unsafe_code` is forbidden in the workspace, so none are needed.

## Open decisions

- Licence for karxel. Every crate above allows MIT or a similar permissive licence.
- `MAX_ROWS` is 134,217,728 (2^27) as an assumption. Memory runs out first in practice.

## Sources

1. https://support.microsoft.com/en-us/office/1672b34d-7043-467e-8e27-269d656771c3
2. https://support.microsoft.com/en-us/excel/average-function
3. https://api.osv.dev/v1/querybatch
4. https://support.microsoft.com/en-US/Excel/set-automatic-data-conversions
5. https://osv.dev/vulnerability/GHSA-m665-v7pm-7grj
6. https://osv.dev/vulnerability/RUSTSEC-2026-0628
