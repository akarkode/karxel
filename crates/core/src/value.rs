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
