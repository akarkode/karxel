use karxel_core::{
    CHUNK_ROWS, CellRange, CellRef, CellValue, Chunk, CoreError, MemoryBudget, RowBatch, Sheet,
    SheetRead, SheetView, SortKey, Storage, TextId,
};
use rayon::prelude::*;
use std::error::Error;
use std::num::NonZeroU32;
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::Instant;

const ROWS: u32 = 10_000_000;
const RSS_LIMIT_MIB: u64 = 4_096;
const CASES: [&str; 5] = ["insert", "table", "sort", "spill", "serial"];

type LoadColumns = fn(u32, u16) -> Vec<Option<Chunk>>;

const REGIONS: [&str; 8] = [
    "Aceh", "Bali", "Banten", "Jambi", "Jakarta", "Lampung", "Maluku", "Papua",
];

#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

fn main() -> Result<ExitCode, Box<dyn Error>> {
    match std::env::args().nth(1) {
        None => run_all(),
        Some(case) => {
            let storage = Storage::new(MemoryBudget::DEFAULT);
            let mut sheet = Sheet::new(Arc::clone(&storage));
            match case.as_str() {
                "insert" => insert(&mut sheet)?,
                "table" => table(&mut sheet)?,
                "sort" => sort(&mut sheet)?,
                "spill" => spill(&mut sheet, "spill", parallel_columns)?,
                "serial" => spill(&mut sheet, "serial", serial_columns)?,
                _ => return Err(format!("unknown case {case}, use one of {CASES:?}").into()),
            }
            println!(
                "{case:<8}{:<34}{:>9} MiB",
                "chunks in memory",
                storage.chunk_bytes() >> 20
            );
            report_rss(&case)
        }
    }
}

fn run_all() -> Result<ExitCode, Box<dyn Error>> {
    let program = std::env::current_exe()?;
    let mut code = ExitCode::SUCCESS;
    for case in CASES {
        if !Command::new(&program).arg(case).status()?.success() {
            println!("{case:<8}FAILED");
            code = ExitCode::FAILURE;
        }
    }
    Ok(code)
}

fn insert(sheet: &mut Sheet) -> Result<(), CoreError> {
    timed("insert", "set 10M numbers one by one", || {
        (0..ROWS).try_for_each(|row| {
            let value = CellValue::Number(f64::from(row));
            sheet.set(CellRef { row, col: 0 }, value).map(drop)
        })
    })?;
    timed("insert", "set 10M repeated texts one by one", || {
        (0..ROWS).try_for_each(|row| {
            let value = CellValue::Text(REGIONS[row as usize % REGIONS.len()]);
            sheet.set(CellRef { row, col: 1 }, value).map(drop)
        })
    })?;
    let view = sheet.view();
    let cold = timed("insert", "sum 10M numbers, cold", || sum(view, 0));
    assert_eq!(cold, f64::from(ROWS) * f64::from(ROWS - 1) / 2.0);
    let middle = CellRef {
        row: ROWS / 2,
        col: 0,
    };
    let warm = timed("insert", "edit one cell and sum again", || {
        sheet.set(middle, CellValue::Number(0.0))?;
        Ok::<_, CoreError>(sum(sheet.view(), 0))
    })?;
    assert_eq!(warm, cold - f64::from(middle.row));
    Ok(())
}

fn table(sheet: &mut Sheet) -> Result<(), CoreError> {
    timed("table", "load 5 number + 5 text columns", || {
        for first_row in (0..ROWS).step_by(CHUNK_ROWS) {
            let mut columns = parallel_columns(first_row, 5);
            columns.extend((0..5).map(|col| {
                let ids = batch_rows(first_row)
                    .map(|row| NonZeroU32::new((row + col) % REGIONS.len() as u32 + 1));
                Some(Chunk::Text {
                    ids: ids.map(|id| id.map(TextId)).collect(),
                })
            }));
            sheet.write(RowBatch {
                first_row,
                columns,
                texts: REGIONS.map(Box::from).to_vec(),
            })?;
        }
        Ok::<_, CoreError>(())
    })?;
    let matches = timed("table", "filter 10M texts", || {
        sheet
            .view()
            .filter_rows(0..ROWS, 5, |value| value == CellValue::Text("Bali"))
    })?;
    assert_eq!(matches.len() as u32, ROWS / REGIONS.len() as u32);
    let by_text = SortKey {
        col: 5,
        descending: false,
    };
    timed("table", "sort 10 columns by text", || {
        sheet.sort(all_rows(10), by_text)
    })?;
    let last = CellRef {
        row: ROWS - 1,
        col: 5,
    };
    let is_last = |value: CellValue<'_>| value == CellValue::Text("Papua");
    assert!(sheet.view().with_value(last, is_last)?);
    Ok(())
}

fn sort(sheet: &mut Sheet) -> Result<(), CoreError> {
    load_numbers(sheet, 1, parallel_columns)?;
    let change = timed("sort", "sort 10M numbers", || {
        sheet.sort(all_rows(1), by_first_column())
    })?;
    assert_sorted(sheet.view(), 1)?;
    timed("sort", "undo the sort", || change.revert(sheet))?;
    let first = CellRef { row: 0, col: 0 };
    let expected = CellValue::Number(number(0, 0));
    assert!(sheet.view().with_value(first, |value| value == expected)?);
    Ok(())
}

fn spill(sheet: &mut Sheet, case: &str, load: LoadColumns) -> Result<(), CoreError> {
    let cols = 40;
    timed(case, "load 10M x 40 numbers", || {
        load_numbers(sheet, cols, load)
    })?;
    timed(case, "sort 40 columns", || {
        sheet.sort(all_rows(cols), by_first_column()).map(drop)
    })?;
    timed(case, "read back and verify", || {
        assert_sorted(sheet.view(), cols)
    })
}

fn load_numbers(sheet: &mut Sheet, cols: u16, load: LoadColumns) -> Result<(), CoreError> {
    (0..ROWS).step_by(CHUNK_ROWS).try_for_each(|first_row| {
        let batch = RowBatch {
            first_row,
            columns: load(first_row, cols),
            texts: Vec::new(),
        };
        sheet.write(batch).map(drop)
    })
}

fn parallel_columns(first_row: u32, cols: u16) -> Vec<Option<Chunk>> {
    (0..cols)
        .into_par_iter()
        .map(|col| Some(number_column(first_row, col)))
        .collect()
}

fn serial_columns(first_row: u32, cols: u16) -> Vec<Option<Chunk>> {
    (0..cols)
        .map(|col| Some(number_column(first_row, col)))
        .collect()
}

fn number_column(first_row: u32, col: u16) -> Chunk {
    let rows = batch_rows(first_row);
    Chunk::Number {
        present: rows.clone().map(|_| true).collect(),
        values: rows.map(|row| number(shuffled(row), col)).collect(),
    }
}

fn batch_rows(first_row: u32) -> std::ops::Range<u32> {
    first_row..ROWS.min(first_row + CHUNK_ROWS as u32)
}

fn shuffled(row: u32) -> u32 {
    (u64::from(row) * 7_654_321 % u64::from(ROWS)) as u32
}

fn number(key: u32, col: u16) -> f64 {
    f64::from(key) + f64::from(col) / 64.0
}

fn all_rows(cols: u16) -> CellRange {
    CellRange {
        start: CellRef { row: 0, col: 0 },
        end: CellRef {
            row: ROWS - 1,
            col: cols - 1,
        },
    }
}

fn by_first_column() -> SortKey {
    SortKey {
        col: 0,
        descending: false,
    }
}

fn sum(view: &SheetView, col: u16) -> f64 {
    let chunks = view.row_count().div_ceil(CHUNK_ROWS as u32);
    let sums = (0..chunks)
        .into_par_iter()
        .map(|index| view.stats(col, index).sum)
        .collect::<Vec<_>>();
    sums.iter().sum()
}

fn assert_sorted(view: &SheetView, cols: u16) -> Result<(), CoreError> {
    let chunks = view.row_count().div_ceil(CHUNK_ROWS as u32);
    assert_eq!(view.row_count(), ROWS);
    (0..cols).try_for_each(|col| {
        (0..chunks).into_par_iter().try_for_each(|index| {
            let first_row = index * CHUNK_ROWS as u32;
            let Some(chunk) = view.load_chunk(col, index)? else {
                return Err(CoreError::RowOutOfBounds(first_row));
            };
            for (row_in_chunk, row) in batch_rows(first_row).enumerate() {
                let expected = CellValue::Number(number(row, col));
                assert_eq!(view.value_in(&chunk, row_in_chunk), expected);
            }
            Ok(())
        })
    })
}

fn timed<T>(case: &str, label: &str, work: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = work();
    let millis = start.elapsed().as_secs_f64() * 1_000.0;
    println!("{case:<8}{label:<34}{millis:>9.1} ms");
    result
}

#[cfg(target_os = "linux")]
fn report_rss(case: &str) -> Result<ExitCode, Box<dyn Error>> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    let peak_kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:")?.split_whitespace().next())
        .ok_or("VmHWM is missing")?
        .parse::<u64>()?;
    let peak_mib = peak_kib.div_ceil(1_024);
    println!(
        "{case:<8}{:<34}{peak_mib:>9} MiB, limit {RSS_LIMIT_MIB}",
        "peak rss"
    );
    Ok(if peak_mib <= RSS_LIMIT_MIB {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(not(target_os = "linux"))]
fn report_rss(case: &str) -> Result<ExitCode, Box<dyn Error>> {
    println!("{case:<8}peak rss is measured on linux only");
    Ok(ExitCode::SUCCESS)
}
