use karxel_core::{
    A1Range, A1Ref, CHUNK_ROWS, CellError, CellRange, CellRef, CellValue, Change, Chunk,
    ChunkState, CoreError, History, MAX_COLS, MAX_ROWS, MemoryBudget, NumberFormat, RowBatch,
    Sheet, SheetRead, SheetView, SortKey, Storage, TextId,
};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SHARED_BUDGET: MemoryBudget = MemoryBudget {
    chunks: 16 << 20,
    ..MemoryBudget::DEFAULT
};
const SMALL_BUDGET: MemoryBudget = MemoryBudget {
    chunks: 4 << 20,
    ..MemoryBudget::DEFAULT
};

fn sheet() -> Sheet {
    Sheet::new(Storage::with_spill_dir(
        MemoryBudget::DEFAULT,
        std::env::temp_dir(),
    ))
}

fn small_sheet(spill_dir: PathBuf) -> (Arc<Storage>, Sheet) {
    let storage = Storage::with_spill_dir(SMALL_BUDGET, spill_dir);
    (Arc::clone(&storage), Sheet::new(storage))
}

fn at(row: u32, col: u16) -> CellRef {
    CellRef { row, col }
}

#[allow(clippy::unwrap_used)]
fn cells(text: &str) -> CellRange {
    text.parse::<A1Range>().map(|range| range.cells()).unwrap()
}

#[allow(clippy::unwrap_used)]
fn show(view: &SheetView, row: u32, col: u16) -> String {
    view.with_value(at(row, col), |value| format!("{value:?}"))
        .unwrap()
}

fn column(view: &SheetView, col: u16) -> Vec<String> {
    (0..view.row_count())
        .map(|row| show(view, row, col))
        .collect()
}

fn numbers(first_row: u32, columns: usize, value: impl Fn(u32, usize) -> f64) -> RowBatch {
    let columns = (0..columns)
        .map(|col| {
            let rows = first_row..first_row + CHUNK_ROWS as u32;
            Chunk::from_values(rows.map(|row| CellValue::Number(value(row, col)))).ok()
        })
        .collect();
    RowBatch {
        first_row,
        columns,
        texts: Vec::new(),
    }
}

fn text_ids(ids: impl IntoIterator<Item = u32>) -> Chunk {
    Chunk::Text {
        ids: ids
            .into_iter()
            .map(|id| NonZeroU32::new(id).map(TextId))
            .collect(),
    }
}

fn step(change: &Change, sheet: &mut Sheet) -> Result<(Change, usize), CoreError> {
    let reverted = change.revert(sheet)?;
    let bytes = reverted.heap_bytes();
    Ok((reverted, bytes))
}

#[test]
fn every_value_type_is_stored_by_address() {
    let mut sheet = sheet();
    let entries = [
        ("A1", CellValue::Number(12.5)),
        ("$B$2", CellValue::Text("hello")),
        ("C70000", CellValue::Bool(true)),
        ("A2", CellValue::Error(CellError::Div0)),
        ("B70000", CellValue::Text("hello")),
        ("XFD1", CellValue::Text("")),
    ];
    for (address, value) in entries {
        let address = address.parse::<A1Ref>().unwrap();
        sheet.set(address.cell, value).unwrap();
    }
    for (address, value) in entries {
        let address = address.parse::<A1Ref>().unwrap();
        assert!(
            sheet
                .view()
                .with_value(address.cell, |stored| stored == value)
                .unwrap()
        );
    }
    assert_eq!(show(sheet.view(), 5, 5), "Empty");
    assert_eq!(sheet.view().row_count(), 70_000);
    assert_eq!(sheet.view().col_count(), MAX_COLS);
}

#[test]
fn cells_outside_the_grid_are_rejected() {
    let mut sheet = sheet();
    let value = CellValue::Number(1.0);
    assert!(sheet.set(at(MAX_ROWS - 1, 0), value).is_ok());
    assert!(matches!(
        sheet.set(at(MAX_ROWS, 0), value),
        Err(CoreError::RowOutOfBounds(MAX_ROWS))
    ));
    assert!(matches!(
        sheet.set(at(0, MAX_COLS), value),
        Err(CoreError::ColumnOutOfBounds(MAX_COLS))
    ));
    assert!(sheet.write(numbers(MAX_ROWS - 1, 1, |_, _| 1.0)).is_err());
    let batch = RowBatch {
        first_row: u32::MAX,
        ..numbers(0, 1, |_, _| 1.0)
    };
    assert!(sheet.write(batch).is_err());
    assert!(sheet.view().load_chunk(0, MAX_ROWS).is_err());
    assert_eq!(sheet.view().stats(MAX_COLS, u32::MAX).numbers, 0);
}

#[test]
fn non_finite_numbers_become_errors() {
    let mut sheet = sheet();
    sheet.set(at(0, 0), CellValue::Number(f64::NAN)).unwrap();
    assert_eq!(show(sheet.view(), 0, 0), "Error(Num)");
}

#[test]
fn clearing_the_last_cells_shrinks_the_used_range() {
    let mut sheet = sheet();
    sheet.set(at(3, 0), CellValue::Number(1.0)).unwrap();
    sheet.set(at(200_000, 4), CellValue::Bool(false)).unwrap();
    sheet.set(at(200_000, 4), CellValue::Empty).unwrap();
    assert_eq!((sheet.view().row_count(), sheet.view().col_count()), (4, 1));
    sheet.clear(cells("A1:XFD134217728")).unwrap();
    assert_eq!((sheet.view().row_count(), sheet.view().col_count()), (0, 0));
}

#[test]
fn snapshots_do_not_see_later_changes() {
    let mut sheet = sheet();
    sheet.set(at(0, 0), CellValue::Text("before")).unwrap();
    sheet.set(at(1, 0), CellValue::Number(1.0)).unwrap();
    let snapshot = sheet.snapshot();
    sheet.set(at(0, 0), CellValue::Text("after")).unwrap();
    sheet.set(at(9, 1), CellValue::Text("new")).unwrap();
    sheet.clear(cells("A2")).unwrap();
    assert_eq!(column(&snapshot, 0), ["Text(\"before\")", "Number(1.0)"]);
    assert_eq!((snapshot.row_count(), snapshot.col_count()), (2, 1));
    assert_eq!(show(sheet.view(), 0, 0), "Text(\"after\")");
}

#[test]
fn repeated_batch_text_is_pooled_and_distinct_text_is_not() {
    let mut sheet = sheet();
    let texts = ["red", "blue", "red", "one", "two", "three"].map(Box::from);
    let batch = RowBatch {
        first_row: 0,
        columns: vec![
            Some(text_ids([1, 2, 3, 0, 1, 2])),
            None,
            Some(text_ids([4, 5, 6, 99])),
        ],
        texts: texts.to_vec(),
    };
    sheet.write(batch).unwrap();
    let pooled = sheet.view().load_chunk(0, 0).unwrap().unwrap();
    let Chunk::Text { ids } = &*pooled else {
        panic!("expected pooled text")
    };
    assert_eq!(ids[0], ids[2]);
    assert_eq!(sheet.view().text(ids[1].unwrap()), "blue");
    let inline = sheet.view().load_chunk(2, 0).unwrap().unwrap();
    assert!(matches!(*inline, Chunk::InlineText { .. }));
    assert_eq!(show(sheet.view(), 2, 2), "Text(\"three\")");
    assert_eq!(show(sheet.view(), 3, 2), "Empty");
}

#[test]
fn full_text_pool_falls_back_to_inline_text() {
    let budget = MemoryBudget {
        text_pool: 0,
        ..MemoryBudget::DEFAULT
    };
    let mut sheet = Sheet::new(Storage::with_spill_dir(budget, std::env::temp_dir()));
    sheet.set(at(0, 0), CellValue::Text("kept")).unwrap();
    let batch = RowBatch {
        first_row: 0,
        columns: vec![None, Some(text_ids([1, 1, 1]))],
        texts: vec!["same".into()],
    };
    sheet.write(batch).unwrap();
    assert_eq!(show(sheet.view(), 0, 0), "Text(\"kept\")");
    assert_eq!(show(sheet.view(), 2, 1), "Text(\"same\")");
}

#[test]
fn unaligned_batches_merge_with_existing_cells() {
    let mut sheet = sheet();
    sheet.set(at(0, 0), CellValue::Text("header")).unwrap();
    sheet.set(at(70_000, 0), CellValue::Bool(true)).unwrap();
    sheet.write(numbers(1, 2, |row, _| f64::from(row))).unwrap();
    assert_eq!(show(sheet.view(), 0, 0), "Text(\"header\")");
    for row in [1, 65_535, 65_536] {
        assert_eq!(show(sheet.view(), row, 0), format!("Number({row}.0)"));
        assert_eq!(show(sheet.view(), row, 1), format!("Number({row}.0)"));
    }
    assert_eq!(show(sheet.view(), 65_537, 0), "Empty");
    assert_eq!(show(sheet.view(), 70_000, 0), "Bool(true)");
}

#[test]
fn stats_follow_edits() {
    let mut sheet = sheet();
    sheet.write(numbers(0, 1, |row, _| f64::from(row))).unwrap();
    let before = sheet.view().stats(0, 0);
    assert_eq!((before.min, before.max), (0.0, 65_535.0));
    assert_eq!(before.sum, 65_535.0 * 65_536.0 / 2.0);
    sheet.set(at(65_535, 0), CellValue::Number(-1.0)).unwrap();
    let after = sheet.view().stats(0, 0);
    assert_eq!((after.min, after.max), (-1.0, 65_534.0));
    assert_eq!(after.sum, before.sum - 65_536.0);
}

#[test]
fn sort_orders_types_like_a_spreadsheet_and_is_stable() {
    let mut sheet = sheet();
    let values = [
        CellValue::Text("banana split"),
        CellValue::Number(2.0),
        CellValue::Empty,
        CellValue::Error(CellError::Ref),
        CellValue::Bool(true),
        CellValue::Number(-3.0),
        CellValue::Text("Banana Boat"),
        CellValue::Number(2.0),
        CellValue::Bool(false),
        CellValue::Text("Éclair"),
        CellValue::Text("éclair"),
    ];
    for (row, value) in (0..).zip(values) {
        sheet.set(at(row, 0), value).unwrap();
        sheet
            .set(at(row, 1), CellValue::Number(f64::from(row)))
            .unwrap();
    }
    let original = column(sheet.view(), 1);
    let rows_after = |sheet: &Sheet| {
        (0..11)
            .map(|row| {
                sheet
                    .view()
                    .with_value(at(row, 1), |value| match value {
                        CellValue::Number(number) => number as u32,
                        _ => u32::MAX,
                    })
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    let key = |descending| SortKey { col: 0, descending };
    let change = sheet.sort(cells("A1:B11"), key(false)).unwrap();
    assert_eq!(rows_after(&sheet), [5, 1, 7, 6, 0, 9, 10, 8, 4, 3, 2]);
    let redo = change.revert(&mut sheet).unwrap();
    assert_eq!(column(sheet.view(), 1), original);
    redo.revert(&mut sheet).unwrap();
    assert_eq!(rows_after(&sheet), [5, 1, 7, 6, 0, 9, 10, 8, 4, 3, 2]);
    change.revert(&mut sheet).unwrap();
    sheet.sort(cells("A1:B11"), key(true)).unwrap();
    assert_eq!(rows_after(&sheet), [3, 4, 8, 9, 10, 0, 6, 1, 7, 5, 2]);
}

#[test]
fn sort_leaves_cells_outside_the_range_alone() {
    let mut sheet = sheet();
    for first_row in [0, CHUNK_ROWS as u32] {
        sheet
            .write(numbers(first_row, 3, |row, _| -f64::from(row)))
            .unwrap();
    }
    let range = CellRange {
        start: at(10, 0),
        end: at(100_000, 1),
    };
    let key = SortKey {
        col: 0,
        descending: false,
    };
    sheet.sort(range, key).unwrap();
    for (row, col, expected) in [
        (9, 0, -9.0),
        (10, 0, -100_000.0),
        (100_000, 1, -10.0),
        (100_001, 1, -100_001.0),
        (10, 2, -10.0),
    ] {
        assert_eq!(
            show(sheet.view(), row, col),
            format!("{:?}", CellValue::Number(expected))
        );
    }
}

#[test]
fn filter_returns_matching_rows_in_order() {
    let mut sheet = sheet();
    sheet.set(at(2, 0), CellValue::Text("x")).unwrap();
    sheet.set(at(150_000, 0), CellValue::Text("x")).unwrap();
    sheet.set(at(150_001, 1), CellValue::Bool(true)).unwrap();
    let is_x = |value: CellValue<'_>| value == CellValue::Text("x");
    let view = sheet.view();
    assert_eq!(
        view.filter_rows(0..MAX_ROWS, 0, is_x).unwrap(),
        [2, 150_000]
    );
    assert_eq!(view.filter_rows(3..150_000, 0, is_x).unwrap(), [0; 0]);
    let blanks = view
        .filter_rows(0..MAX_ROWS, 0, |value| value == CellValue::Empty)
        .unwrap();
    assert_eq!(blanks.len(), 150_000);
}

#[test]
fn number_format_is_kept_per_column() {
    let mut sheet = sheet();
    sheet.set_number_format(3, NumberFormat::Date).unwrap();
    assert_eq!(sheet.view().number_format(3), NumberFormat::Date);
    assert_eq!(sheet.view().number_format(4), NumberFormat::General);
    assert!(
        sheet
            .set_number_format(MAX_COLS, NumberFormat::Date)
            .is_err()
    );
}

#[test]
fn history_reverts_every_kind_of_change() {
    let mut sheet = sheet();
    let mut history = History::new(MemoryBudget::DEFAULT.history);
    let mut states = vec![column(sheet.view(), 0)];
    let mut record = |sheet: &Sheet, change: Change| {
        let bytes = change.heap_bytes();
        history.record(change, bytes);
        states.push(column(sheet.view(), 0));
    };
    for (row, value) in (0..).zip([3.0, 1.0, 2.0]) {
        let change = sheet.set(at(row, 0), CellValue::Number(value)).unwrap();
        record(&sheet, change);
    }
    let change = sheet.set(at(1, 0), CellValue::Text("one")).unwrap();
    record(&sheet, change);
    let key = SortKey {
        col: 0,
        descending: true,
    };
    let change = sheet.sort(cells("A1:A3"), key).unwrap();
    record(&sheet, change);
    let change = sheet
        .write(RowBatch {
            first_row: 2,
            columns: vec![Chunk::from_values([CellValue::Bool(true); 2_000]).ok()],
            texts: Vec::new(),
        })
        .unwrap();
    record(&sheet, change);
    let change = sheet.clear(cells("A2:A5")).unwrap();
    record(&sheet, change);

    for state in states.iter().rev().skip(1) {
        assert!(history.undo(|change| step(change, &mut sheet)).unwrap());
        assert_eq!(&column(sheet.view(), 0), state);
    }
    assert!(!history.undo(|change| step(change, &mut sheet)).unwrap());
    for state in &states[1..] {
        assert!(history.redo(|change| step(change, &mut sheet)).unwrap());
        assert_eq!(&column(sheet.view(), 0), state);
    }
    assert!(!history.redo(|change| step(change, &mut sheet)).unwrap());
}

#[test]
fn spilled_data_reads_back_and_stays_within_budget() {
    let (storage, mut sheet) = small_sheet(std::env::temp_dir());
    let value = |row: u32, col: usize| f64::from(row) * 10.0 + col as f64;
    for chunk in 0..6 {
        sheet
            .write(numbers(chunk * CHUNK_ROWS as u32, 5, value))
            .unwrap();
        assert!(storage.chunk_bytes() <= SMALL_BUDGET.chunks);
    }
    let snapshot = sheet.snapshot();
    let first = at(0, 0);
    sheet.set(first, CellValue::Text("edited")).unwrap();
    for col in 0..5 {
        for index in 0..6 {
            let first_row = index * CHUNK_ROWS as u32;
            assert_eq!(snapshot.stats(col, index).min, value(first_row, col.into()));
            let chunk = snapshot.load_chunk(col, index).unwrap().unwrap();
            for row in 0..CHUNK_ROWS {
                assert_eq!(
                    snapshot.value_in(&chunk, row),
                    CellValue::Number(value(first_row + row as u32, col.into()))
                );
            }
        }
    }
    assert_eq!(show(sheet.view(), 0, 0), "Text(\"edited\")");
    assert!(storage.chunk_bytes() <= SMALL_BUDGET.chunks);
}

#[test]
fn polling_a_spilled_chunk_loads_it_in_the_background() {
    let (_storage, mut sheet) = small_sheet(std::env::temp_dir());
    for chunk in 0..12 {
        sheet
            .write(numbers(chunk * CHUNK_ROWS as u32, 1, |row, _| row.into()))
            .unwrap();
    }
    let view = sheet.view();
    assert!(matches!(view.poll_chunk(7, 0), Ok(ChunkState::Empty)));
    assert!(matches!(view.poll_chunk(0, 0), Ok(ChunkState::Loading)));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match view.poll_chunk(0, 0).unwrap() {
            ChunkState::Ready(chunk) => {
                assert_eq!(view.value_in(&chunk, 9), CellValue::Number(9.0));
                break;
            }
            _ => assert!(Instant::now() < deadline),
        }
        std::thread::yield_now();
    }
}

#[test]
fn failed_spill_keeps_all_data() {
    let blocker = tempfile::NamedTempFile::new().unwrap();
    let (_storage, mut sheet) = small_sheet(blocker.path().join("not-a-directory"));
    let mut written = 0;
    let error = loop {
        let first_row = written * CHUNK_ROWS as u32;
        match sheet.write(numbers(first_row, 1, |row, _| row.into())) {
            Ok(_) => written += 1,
            Err(error) => break error,
        }
    };
    assert!(matches!(error, CoreError::Spill(_)), "{error}");
    assert!(written >= 6);
    assert!(sheet.set(at(0, 0), CellValue::Bool(true)).is_err());
    assert_eq!(sheet.view().row_count(), written * CHUNK_ROWS as u32);
    for row in (0..sheet.view().row_count()).step_by(4_099) {
        assert_eq!(show(sheet.view(), row, 0), format!("Number({row}.0)"));
    }
}

#[test]
fn data_larger_than_the_budget_is_refused() {
    let (storage, mut sheet) = small_sheet(std::env::temp_dir());
    let huge = "x".repeat(SMALL_BUDGET.chunks);
    assert!(matches!(
        sheet.set(at(0, 0), CellValue::Text(&huge)),
        Err(CoreError::OverBudget { .. })
    ));
    assert_eq!(show(sheet.view(), 0, 0), "Empty");
    drop(sheet);
    assert_eq!((storage.chunk_bytes(), storage.text_bytes()), (0, 0));
}

#[test]
fn parallel_readers_agree_while_chunks_are_evicted() {
    let storage = Storage::with_spill_dir(SHARED_BUDGET, std::env::temp_dir());
    let mut sheet = Sheet::new(Arc::clone(&storage));
    for chunk in 0..64 {
        sheet
            .write(numbers(chunk * CHUNK_ROWS as u32, 1, |row, _| row.into()))
            .unwrap();
    }
    std::thread::scope(|scope| {
        for reader in 0..4 {
            let snapshot = sheet.snapshot();
            scope.spawn(move || {
                for step in 0..200u32 {
                    let index = (step * 7 + reader * 3) % 64;
                    let chunk = snapshot.load_chunk(0, index).unwrap().unwrap();
                    let first_row = f64::from(index * CHUNK_ROWS as u32);
                    assert_eq!(snapshot.value_in(&chunk, 0), CellValue::Number(first_row));
                }
            });
        }
        for step in 0..200u32 {
            let row = step * 5_003 % (64 * CHUNK_ROWS as u32);
            sheet.set(at(row, 0), CellValue::Number(-1.0)).unwrap();
        }
    });
    assert!(storage.chunk_bytes() <= SHARED_BUDGET.chunks);
}
