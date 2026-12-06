//! Headless editor core: rope/piece-table buffer, multi-cursor edits,
//! Tree-sitter AST parsing, and unified diff engine interfaces.

use std::path::PathBuf;

/// Byte-offset selection supporting multi-cursor editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

/// Atomic edit operation applied to a text buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub start_byte: usize,
    pub end_byte: usize,
    pub replacement: String,
}

/// Abstraction over the backing text storage (rope / piece table).
pub trait TextBuffer {
    fn len_bytes(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len_bytes() == 0
    }
    fn text(&self) -> String;
    fn apply_edit(&mut self, edit: TextEdit);
}

/// Placeholder for unified file diff hunks produced by agents or Git.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: PathBuf,
    pub hunks: Vec<TextEdit>,
}
