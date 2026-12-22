# CLAUDE.md — karxel

## Project Mission & Scale Target
**karxel** is an ultra-lightweight, cross-platform (Linux first, then Windows) spreadsheet application built in **Rust**, engineered to surpass Microsoft Excel's row limit by **10x**.
- **Data scale target:** Load, render, sort, filter, and evaluate at least **5M–10M+ rows/cells** without crashes, UI freezes, or OOM.
- **Performance target:** Instant startup, minimal RAM footprint, and steady 60 FPS scrolling on multi-million-row datasets.
- **Memory budget:** Total RSS must stay **<= 4 GB RAM** (designed to run smoothly on 8 GB RAM laptops) even with **5M–10M+ rows** loaded.

## Engineering Rules (Strict)

### 1. Zero Comments Policy
- **No comments in code** (`//`, `/* */`, `///`, `//!`), except strictly required compiler/linter directives like `#[allow(...)]` when unavoidable.
- Write **self-documenting code**: use clear, descriptive, idiomatic Rust naming for functions, structs, enums, and variables.
- Never leave commented-out code, `TODO`s, or explanatory notes inside `.rs` files.

### 2. Clean, Effective & Minimal Code
- Keep architecture clean and modular (Cargo workspace: `core`, `formula`, `io`, `ui`) with zero unnecessary abstractions.
- Avoid heap allocations in hot paths: prefer `&str`, slices, iterators, `SmallVec`, and string interning for repeated data.
- Do not add new dependencies if a problem can be solved cleanly with `std` or existing lightweight crates.
- Handle all errors explicitly with `Result` and structured error types (no `unwrap()` or `expect()` in production paths).

### 3. High-Scale Architecture (5M+ Rows)
- **Columnar / Chunked Storage:** Never use `HashMap<CellCoord, Cell>` for the primary grid. Use columnar storage (*Structure of Arrays* / chunked columns) or sparse paged storage for cache locality and low memory overhead.
- **String Interning:** Deduplicate repeated text values using dictionary encoding / string interning.
- **Virtual Scrolling & Lazy Rendering:** Only render rows and columns visible in the current viewport. Never materialize 5M+ rows into UI widget memory.
- **Streaming I/O:** `.csv` and `.xlsx` readers/writers must stream in chunks (never load entire raw files into a single `String`/`Vec<u8>`). Use memory-mapped files (`mmap`) where appropriate for large reads.
- **Incremental & Parallel Formula Engine:** Evaluate formulas via a dependency graph that only recomputes dirty/affected cells. Parallelize multi-million-row aggregations (`SUM`, `AVG`, `MIN`, `MAX`, `COUNT`) using `rayon`.
- **Bounded Memory & Spill-to-Disk:** Enforce strict heap budgets per subsystem (storage, formula cache, I/O buffers). When a dataset exceeds the 4 GB RAM budget, spill cold chunks to temporary disk storage or read via `mmap` paging instead of allocating unbounded RAM.

### 4. Git Commit Rules
- **Never include `Co-Authored-By:`** (or any AI attribution trailer) in commit messages.
- Use concise **Conventional Commits**:
  - `feat(core): add chunked columnar storage for 10m rows`
  - `perf(formula): parallelize range aggregation with rayon`
  - `fix(io): handle streaming csv chunk boundary`
  - `test(core): add benchmark and edge case tests`
- Commit once per completed feature after all checks pass.

### 5. Rust Skills & Verification Workflow
- Follow conventions and best practices from: `https://github.com/actionbook/rust-skills/tree/main/skills`.
- Before committing any feature, all checks must pass on Linux:
  ```bash
  cargo fmt --check
  cargo clippy --all-targets -- -D warnings
  cargo test