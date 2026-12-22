use std::num::NonZeroU32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextId(pub NonZeroU32);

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

impl CellError {
    const ALL: [Self; 7] = [
        Self::Div0,
        Self::Value,
        Self::Ref,
        Self::Name,
        Self::Num,
        Self::NotAvailable,
        Self::Cycle,
    ];

    pub(crate) fn from_code(code: u64) -> Option<Self> {
        Self::ALL.get(usize::try_from(code).ok()?).copied()
    }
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

impl CellKind {
    pub(crate) fn from_code(code: u8) -> Option<Self> {
        [
            Self::Empty,
            Self::Number,
            Self::Bool,
            Self::Text,
            Self::Error,
        ]
        .get(usize::from(code))
        .copied()
    }
}
