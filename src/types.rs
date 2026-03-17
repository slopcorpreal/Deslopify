use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TargetSnippet {
    pub file_path: PathBuf,
    pub line_start: usize,
    pub line_end: usize,
    pub source_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CriticVerdict {
    pub is_slop: bool,
    pub explanation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchitectAction {
    pub action: String,
    pub file: PathBuf,
    pub description: String,
}
