use crate::{MAX_COLS, MAX_ROWS};
use std::fmt;
use std::str::FromStr;

const LETTERS: u32 = 26;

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

impl CellRange {
    pub fn new(corner: CellRef, opposite: CellRef) -> Self {
        Self {
            start: CellRef {
                row: corner.row.min(opposite.row),
                col: corner.col.min(opposite.col),
            },
            end: CellRef {
                row: corner.row.max(opposite.row),
                col: corner.col.max(opposite.col),
            },
        }
    }

    pub fn single(cell: CellRef) -> Self {
        Self {
            start: cell,
            end: cell,
        }
    }

    pub fn contains(&self, cell: CellRef) -> bool {
        (self.start.row..=self.end.row).contains(&cell.row)
            && (self.start.col..=self.end.col).contains(&cell.col)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    #[error("not a cell address")]
    Syntax,
    #[error("address is outside the grid")]
    OutOfBounds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColumnName(pub u16);

impl fmt::Display for ColumnName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut letters = [0u8; 4];
        let mut start = letters.len();
        let mut rest = u32::from(self.0) + 1;
        while rest > 0 && start > 0 {
            start -= 1;
            letters[start] = b'A' + ((rest - 1) % LETTERS) as u8;
            rest = (rest - 1) / LETTERS;
        }
        letters[start..]
            .iter()
            .try_for_each(|&letter| fmt::Write::write_char(f, char::from(letter)))
    }
}

impl FromStr for ColumnName {
    type Err = AddressError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            return Err(AddressError::Syntax);
        }
        let number = text
            .bytes()
            .try_fold(0u32, |number, byte| {
                let digit = u32::from(byte.to_ascii_uppercase() - b'A') + 1;
                number.checked_mul(LETTERS)?.checked_add(digit)
            })
            .ok_or(AddressError::OutOfBounds)?;
        u16::try_from(number - 1)
            .ok()
            .filter(|&col| col < MAX_COLS)
            .map(Self)
            .ok_or(AddressError::OutOfBounds)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct A1Ref {
    pub cell: CellRef,
    pub row_absolute: bool,
    pub col_absolute: bool,
}

impl fmt::Display for A1Ref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let marker = |absolute| if absolute { "$" } else { "" };
        write!(
            f,
            "{}{}{}{}",
            marker(self.col_absolute),
            ColumnName(self.cell.col),
            marker(self.row_absolute),
            u64::from(self.cell.row) + 1
        )
    }
}

impl FromStr for A1Ref {
    type Err = AddressError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (col_absolute, text) = strip_marker(text);
        let letters = text
            .find(|c: char| !c.is_ascii_alphabetic())
            .ok_or(AddressError::Syntax)?;
        let (name, text) = text.split_at(letters);
        let (row_absolute, digits) = strip_marker(text);
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(AddressError::Syntax);
        }
        let ColumnName(col) = name.parse()?;
        let row = digits
            .parse::<u32>()
            .ok()
            .and_then(|number| number.checked_sub(1))
            .filter(|&row| row < MAX_ROWS)
            .ok_or(AddressError::OutOfBounds)?;
        Ok(Self {
            cell: CellRef { row, col },
            row_absolute,
            col_absolute,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct A1Range {
    pub start: A1Ref,
    pub end: A1Ref,
}

impl A1Range {
    pub fn cells(&self) -> CellRange {
        CellRange::new(self.start.cell, self.end.cell)
    }
}

impl fmt::Display for A1Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.start)?;
        if self.start == self.end {
            Ok(())
        } else {
            write!(f, ":{}", self.end)
        }
    }
}

impl FromStr for A1Range {
    type Err = AddressError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (start, end) = text.split_once(':').unwrap_or((text, text));
        Ok(Self {
            start: start.parse()?,
            end: end.parse()?,
        })
    }
}

fn strip_marker(text: &str) -> (bool, &str) {
    match text.strip_prefix('$') {
        Some(rest) => (true, rest),
        None => (false, text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_names_round_trip() {
        for (col, name) in [
            (0, "A"),
            (25, "Z"),
            (26, "AA"),
            (701, "ZZ"),
            (702, "AAA"),
            (16_383, "XFD"),
        ] {
            assert_eq!(ColumnName(col).to_string(), name);
        }
        for col in 0..MAX_COLS {
            assert_eq!(ColumnName(col).to_string().parse(), Ok(ColumnName(col)));
        }
    }

    #[test]
    fn references_round_trip() {
        for text in ["A1", "$A1", "A$1", "$A$1", "XFD134217728", "$BC$42"] {
            assert_eq!(text.parse::<A1Ref>().unwrap().to_string(), text);
        }
        let lowercase = "$b$3".parse::<A1Ref>().unwrap();
        assert_eq!(lowercase.cell, CellRef { row: 2, col: 1 });
        assert!(lowercase.row_absolute && lowercase.col_absolute);
    }

    #[test]
    fn invalid_references_are_rejected() {
        for text in [
            "", "$", "A", "1", "$1", "A$", "A-1", "A+1", "$$A1", "A1B", "Ä1", "A１",
        ] {
            assert_eq!(text.parse::<A1Ref>(), Err(AddressError::Syntax), "{text}");
        }
        for text in ["A0", "XFE1", "A134217729", "ZZZZZZZZZ1", "A99999999999"] {
            assert_eq!(
                text.parse::<A1Ref>(),
                Err(AddressError::OutOfBounds),
                "{text}"
            );
        }
    }

    #[test]
    fn ranges_normalize_and_print() {
        let range = "$C$9:A2".parse::<A1Range>().unwrap();
        assert_eq!(range.to_string(), "$C$9:A2");
        assert_eq!(
            range.cells(),
            CellRange {
                start: CellRef { row: 1, col: 0 },
                end: CellRef { row: 8, col: 2 },
            }
        );
        assert!(range.cells().contains(CellRef { row: 8, col: 1 }));
        assert!(!range.cells().contains(CellRef { row: 9, col: 1 }));
        assert_eq!("B2".parse::<A1Range>().unwrap().to_string(), "B2");
        assert!("A1:B2:C3".parse::<A1Range>().is_err());
        assert!("A1:".parse::<A1Range>().is_err());
    }
}
