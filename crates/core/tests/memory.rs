#![cfg(target_os = "linux")]

use karxel_core::{
    CHUNK_ROWS, CellRange, CellRef, CellValue, Chunk, MemoryBudget, RowBatch, Sheet, SheetRead,
    SortKey, Storage,
};

#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

const ROWS: u32 = 2_000_000;
const COLS: u16 = 24;
const BUDGET_MIB: usize = 64;
const OVERHEAD_MIB: usize = 96;
const THREADS: usize = 4;

fn peak_rss_mib() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?;
    let kib = line.split_whitespace().next()?.parse::<usize>().ok()?;
    Some(kib.div_ceil(1_024))
}

fn number(row: u32, col: u16) -> f64 {
    f64::from(row) * 32.0 + f64::from(col)
}

#[test]
fn peak_rss_stays_bounded_when_data_exceeds_the_budget() {
    let budget = MemoryBudget {
        chunks: BUDGET_MIB << 20,
        ..MemoryBudget::DEFAULT
    };
    let mut sheet = Sheet::new(Storage::with_spill_dir(budget, std::env::temp_dir()));
    for first_row in (0..ROWS).step_by(CHUNK_ROWS) {
        let rows = first_row..ROWS.min(first_row + CHUNK_ROWS as u32);
        let columns = (0..COLS).map(|col| {
            let values = rows.clone().map(|row| number(ROWS - 1 - row, col));
            Chunk::from_values(values.map(CellValue::Number)).ok()
        });
        let batch = RowBatch {
            first_row,
            columns: columns.collect(),
            texts: Vec::new(),
        };
        sheet.write(batch).unwrap();
    }
    let everything = CellRange {
        start: CellRef { row: 0, col: 0 },
        end: CellRef {
            row: ROWS - 1,
            col: COLS - 1,
        },
    };
    let key = SortKey {
        col: 0,
        descending: false,
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(THREADS)
        .build()
        .unwrap();
    pool.install(|| sheet.sort(everything, key)).unwrap();

    let view = sheet.view();
    assert_eq!(view.row_count(), ROWS);
    for col in 0..COLS {
        for index in 0..ROWS.div_ceil(CHUNK_ROWS as u32) {
            let chunk = view.load_chunk(col, index).unwrap().unwrap();
            for row in 0..chunk.rows() {
                let expected = number(index * CHUNK_ROWS as u32 + row as u32, col);
                assert_eq!(view.value_in(&chunk, row), CellValue::Number(expected));
            }
        }
    }
    let raw_mib = (ROWS as usize * usize::from(COLS) * size_of::<f64>()) >> 20;
    assert!(raw_mib > 5 * BUDGET_MIB);
    let peak = peak_rss_mib().unwrap();
    assert!(peak <= BUDGET_MIB + OVERHEAD_MIB, "peak rss is {peak} MiB");
}
