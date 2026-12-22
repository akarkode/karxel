use karxel_core::{
    CHUNK_ROWS, CellError, CellRange, CellRef, CellValue, Change, Chunk, CoreError, History,
    MemoryBudget, RowBatch, Sheet, SheetRead, SheetView, SortKey, Storage, TextId,
};
use proptest::prelude::*;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::Arc;

const COLS: u16 = 3;
const FIRST_ROW: u32 = CHUNK_ROWS as u32 - 6;
const ROWS: u32 = 12;
const BALLAST_COL: u16 = 10;
const BALLAST_CHUNKS: u32 = 40;
const SPILLING_BUDGET: MemoryBudget = MemoryBudget {
    chunks: 16 << 20,
    ..MemoryBudget::DEFAULT
};

type Model = BTreeMap<(u32, u16), Value>;

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Empty,
    Number(f64),
    Bool(bool),
    Text(String),
    Error(CellError),
}

impl Value {
    fn borrow(&self) -> CellValue<'_> {
        match self {
            Self::Empty => CellValue::Empty,
            Self::Number(number) => CellValue::Number(*number),
            Self::Bool(flag) => CellValue::Bool(*flag),
            Self::Text(text) => CellValue::Text(text),
            Self::Error(error) => CellValue::Error(*error),
        }
    }

    fn sort_class(&self) -> u8 {
        match self {
            Self::Number(_) => 0,
            Self::Text(_) => 1,
            Self::Bool(_) => 2,
            Self::Error(_) => 3,
            Self::Empty => 4,
        }
    }

    fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => a.total_cmp(b),
            (Self::Text(a), Self::Text(b)) => a.to_lowercase().cmp(&b.to_lowercase()),
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            (Self::Error(a), Self::Error(b)) => (*a as u8).cmp(&(*b as u8)),
            _ => self.sort_class().cmp(&other.sort_class()),
        }
    }
}

#[derive(Clone, Debug)]
enum Action {
    Set(CellRef, Value),
    Clear(CellRange),
    Write(u32, Vec<Vec<Value>>, bool),
    Sort(CellRange, SortKey),
    Undo,
    Redo,
    Snapshot,
}

fn value() -> impl Strategy<Value = Value> {
    prop_oneof![
        2 => Just(Value::Empty),
        3 => (-50i32..50).prop_map(|number| Value::Number(f64::from(number) / 4.0)),
        1 => any::<bool>().prop_map(Value::Bool),
        3 => "[a-cA-Cé]{0,12}".prop_map(Value::Text),
        1 => prop_oneof![Just(CellError::Div0), Just(CellError::Cycle)].prop_map(Value::Error),
    ]
}

fn column() -> impl Strategy<Value = Vec<Value>> {
    let number = (0i32..9).prop_map(|number| Value::Number(number.into()));
    let text = "[ab]{1,2}".prop_map(Value::Text);
    prop_oneof![
        prop::collection::vec(value(), 0..8),
        prop::collection::vec(number, 0..8),
        prop::collection::vec(text, 0..8),
    ]
}

fn cell() -> impl Strategy<Value = CellRef> {
    (FIRST_ROW..FIRST_ROW + ROWS, 0..COLS).prop_map(|(row, col)| CellRef { row, col })
}

fn range() -> impl Strategy<Value = CellRange> {
    prop_oneof![
        3 => (cell(), cell()).prop_map(|(a, b)| CellRange::new(a, b)),
        1 => (0..COLS, 0..COLS).prop_map(|(a, b)| {
            CellRange::new(
                CellRef { row: 0, col: a },
                CellRef {
                    row: 2 * CHUNK_ROWS as u32,
                    col: b,
                },
            )
        }),
    ]
}

fn action() -> impl Strategy<Value = Action> {
    prop_oneof![
        8 => (cell(), value()).prop_map(|(at, value)| Action::Set(at, value)),
        2 => range().prop_map(Action::Clear),
        3 => (
            FIRST_ROW..FIRST_ROW + ROWS,
            prop::collection::vec(column(), 0..=usize::from(COLS)),
            any::<bool>(),
        )
            .prop_map(|(row, columns, pooled)| Action::Write(row, columns, pooled)),
        2 => (range(), 0..COLS, any::<bool>())
            .prop_map(|(range, col, descending)| Action::Sort(range, SortKey { col, descending })),
        4 => Just(Action::Undo),
        3 => Just(Action::Redo),
        1 => Just(Action::Snapshot),
    ]
}

fn batch(first_row: u32, columns: &[Vec<Value>], pooled: bool) -> Result<RowBatch, CoreError> {
    let mut texts = Vec::new();
    let columns = columns
        .iter()
        .map(|column| {
            let is_text = |value: &Value| matches!(value, Value::Text(_));
            if !pooled || !column.iter().all(is_text) {
                return Chunk::from_values(column.iter().map(Value::borrow)).map(Some);
            }
            let ids = column.iter().map(|value| {
                if let Value::Text(text) = value {
                    texts.push(text.as_str().into());
                }
                NonZeroU32::new(texts.len() as u32).map(TextId)
            });
            Ok(Some(Chunk::Text { ids: ids.collect() }))
        })
        .collect::<Result<_, CoreError>>()?;
    Ok(RowBatch {
        first_row,
        columns,
        texts,
    })
}

fn put(model: &mut Model, row: u32, col: u16, value: &Value) {
    if *value == Value::Empty {
        model.remove(&(row, col));
    } else {
        model.insert((row, col), value.clone());
    }
}

fn sort(model: &mut Model, range: CellRange, key: SortKey) {
    let last_row = model.keys().map(|&(row, _)| row).max().unwrap_or(0);
    let rows = range.start.row..=range.end.row.min(last_row);
    let at = |row, col| model.get(&(row, col)).cloned().unwrap_or(Value::Empty);
    let (mut order, blank) =
        rows.partition::<Vec<_>, _>(|&row| model.contains_key(&(row, key.col)));
    order.sort_by(|&a, &b| {
        let (a, b) = (at(a, key.col), at(b, key.col));
        if key.descending {
            b.compare(&a)
        } else {
            a.compare(&b)
        }
    });
    order.extend(blank);
    let cols = range.start.col..=range.end.col;
    let mut sorted = model.clone();
    sorted.retain(|&(row, col), _| !range.contains(CellRef { row, col }));
    for (row, source) in (range.start.row..).zip(order) {
        for (&(_, col), value) in model.range((source, *cols.start())..=(source, *cols.end())) {
            sorted.insert((row, col), value.clone());
        }
    }
    *model = sorted;
}

fn check(view: &SheetView, model: &Model) -> Result<(), TestCaseError> {
    let mut found = Model::new();
    for col in 0..COLS {
        for index in 0..=2 {
            let Some(chunk) = view.load_chunk(col, index).map_err(fail)? else {
                continue;
            };
            let first_row = index * CHUNK_ROWS as u32;
            let mut numbers = 0;
            for row in 0..chunk.rows() {
                let value = match view.value_in(&chunk, row) {
                    CellValue::Empty => continue,
                    CellValue::Number(number) => {
                        numbers += 1;
                        Value::Number(number)
                    }
                    CellValue::Bool(flag) => Value::Bool(flag),
                    CellValue::Text(text) => Value::Text(text.to_owned()),
                    CellValue::Error(error) => Value::Error(error),
                };
                found.insert((first_row + row as u32, col), value);
            }
            prop_assert_eq!(view.stats(col, index).numbers, numbers);
        }
    }
    prop_assert_eq!(&found, model);
    Ok(())
}

fn fail(error: CoreError) -> TestCaseError {
    TestCaseError::fail(error.to_string())
}

fn step(change: &Change, sheet: &mut Sheet) -> Result<(Change, usize), CoreError> {
    let reverted = change.revert(sheet)?;
    let bytes = reverted.heap_bytes();
    Ok((reverted, bytes))
}

fn run(sheet: &mut Sheet, actions: &[Action]) -> Result<(), TestCaseError> {
    let has_ballast = sheet.view().row_count() > 0;
    let mut history = History::new(MemoryBudget::DEFAULT.history);
    let mut states = vec![Model::new()];
    let mut current = 0;
    let mut snapshots = Vec::new();
    for action in actions {
        let mut model = states[current].clone();
        let change = match action {
            Action::Set(at, value) => {
                put(&mut model, at.row, at.col, value);
                sheet.set(*at, value.borrow())
            }
            Action::Clear(range) => {
                model.retain(|&(row, col), _| !range.contains(CellRef { row, col }));
                sheet.clear(*range)
            }
            Action::Write(first_row, columns, pooled) => {
                for (col, column) in (0..).zip(columns) {
                    for (row, value) in (*first_row..).zip(column) {
                        if *value != Value::Empty {
                            put(&mut model, row, col, value);
                        }
                    }
                }
                sheet.write(batch(*first_row, columns, *pooled).map_err(fail)?)
            }
            Action::Sort(range, key) => {
                if has_ballast && range.end.row >= FIRST_ROW + 2 * ROWS {
                    continue;
                }
                sort(&mut model, *range, *key);
                sheet.sort(*range, *key)
            }
            Action::Undo => {
                let undone = history.undo(|change| step(change, sheet)).map_err(fail)?;
                prop_assert_eq!(undone, current > 0);
                current -= usize::from(undone);
                check(sheet.view(), &states[current])?;
                continue;
            }
            Action::Redo => {
                let redone = history.redo(|change| step(change, sheet)).map_err(fail)?;
                prop_assert_eq!(redone, current + 1 < states.len());
                current += usize::from(redone);
                check(sheet.view(), &states[current])?;
                continue;
            }
            Action::Snapshot => {
                snapshots.push((sheet.snapshot(), model));
                continue;
            }
        }
        .map_err(fail)?;
        let bytes = change.heap_bytes();
        history.record(change, bytes);
        check(sheet.view(), &model)?;
        states.truncate(current + 1);
        states.push(model);
        current += 1;
    }
    for (snapshot, model) in &snapshots {
        check(snapshot, model)?;
    }
    Ok(())
}

fn add_ballast(sheet: &mut Sheet) -> Result<(), CoreError> {
    for index in 0..BALLAST_CHUNKS {
        let first_row = index * CHUNK_ROWS as u32;
        let rows = first_row..first_row + CHUNK_ROWS as u32;
        let ballast = Chunk::Number {
            values: rows.map(f64::from).collect(),
            present: std::iter::repeat_n(true, CHUNK_ROWS).collect(),
        };
        let mut columns = vec![None; usize::from(BALLAST_COL)];
        columns.push(Some(ballast));
        sheet.write(RowBatch {
            first_row,
            columns,
            texts: Vec::new(),
        })?;
    }
    Ok(())
}

fn ballast_sum(view: &SheetView) -> Result<f64, CoreError> {
    let mut sum = 0.0;
    for index in 0..BALLAST_CHUNKS {
        if let Some(chunk) = view.load_chunk(BALLAST_COL, index)? {
            for row in 0..chunk.rows() {
                if let CellValue::Number(number) = view.value_in(&chunk, row) {
                    sum += number;
                }
            }
        }
    }
    Ok(sum)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn sheet_matches_model(actions in prop::collection::vec(action(), 1..40)) {
        let storage = Storage::with_spill_dir(MemoryBudget::DEFAULT, std::env::temp_dir());
        run(&mut Sheet::new(storage), &actions)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    #[test]
    fn sheet_matches_model_while_spilling(actions in prop::collection::vec(action(), 1..30)) {
        let storage = Storage::with_spill_dir(SPILLING_BUDGET, std::env::temp_dir());
        let mut sheet = Sheet::new(Arc::clone(&storage));
        add_ballast(&mut sheet).map_err(fail)?;
        for actions in actions.chunks(5) {
            let before = sheet.snapshot();
            run(&mut sheet, actions)?;
            ballast_sum(sheet.view()).map_err(fail)?;
            prop_assert!(storage.chunk_bytes() <= SPILLING_BUDGET.chunks);
            let everything = CellRange::new(
                CellRef { row: 0, col: 0 },
                CellRef { row: 3 * CHUNK_ROWS as u32, col: COLS - 1 },
            );
            sheet.clear(everything).map_err(fail)?;
            drop(before);
        }
        let rows = f64::from(BALLAST_CHUNKS) * CHUNK_ROWS as f64;
        prop_assert_eq!(ballast_sum(sheet.view()).map_err(fail)?, rows * (rows - 1.0) / 2.0);
    }
}
