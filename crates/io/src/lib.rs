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
