//! Headless editor core: text buffer with multi-cursor batch edits,
//! Myers unified diff engine (backed by `similar`), and 3-way Git merge resolver.

pub mod merge;

use std::path::PathBuf;

pub use merge::{
    has_conflict_markers, parse_conflict_markers, resolve_all_conflicts, resolve_conflict,
    ConflictHunk, MergeChoice,
};
use serde::{Deserialize, Serialize};
use similar::TextDiff;

/// Byte-offset selection supporting multi-cursor editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn range(&self) -> (usize, usize) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

/// Atomic byte-range edit operation applied to a text buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    pub start_byte: usize,
    pub end_byte: usize,
    pub replacement: String,
}

/// Abstraction over backing text storage (swappable with Rope/Piece-table).
pub trait TextBuffer {
    fn len_bytes(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len_bytes() == 0
    }
    fn text(&self) -> String;
    fn apply_edit(&mut self, edit: TextEdit);
}

/// In-memory text buffer supporting deterministic multi-cursor transactions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StringBuffer {
    content: String,
}

impl StringBuffer {
    pub fn new(initial: impl Into<String>) -> Self {
        Self {
            content: initial.into(),
        }
    }

    /// Apply multiple non-overlapping edits atomically (sorted reverse by start byte).
    pub fn apply_edits(&mut self, mut edits: Vec<TextEdit>) {
        edits.sort_by_key(|a| std::cmp::Reverse(a.start_byte));
        for edit in edits {
            self.apply_edit(edit);
        }
    }
}

impl TextBuffer for StringBuffer {
    fn len_bytes(&self) -> usize {
        self.content.len()
    }

    fn text(&self) -> String {
        self.content.clone()
    }

    fn apply_edit(&mut self, edit: TextEdit) {
        let len = self.content.len();
        let start = edit.start_byte.min(len);
        let end = edit.end_byte.min(len).max(start);
        if self.content.is_char_boundary(start) && self.content.is_char_boundary(end) {
            self.content.replace_range(start..end, &edit.replacement);
        }
    }
}

/// Unified diff summary produced for inline `Ctrl+K` / Agent Composer previews.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: PathBuf,
    pub unified: String,
    pub insertions: usize,
    pub deletions: usize,
}

/// Compute a standard unified diff (`--- a/...`, `+++ b/...`) between `old` and `new`.
pub fn compute_unified_diff(path: impl Into<PathBuf>, old: &str, new: &str) -> FileDiff {
    let path = path.into();
    let label = path.to_string_lossy().replace('\\', "/");
    let diff = TextDiff::from_lines(old, new);

    let mut insertions = 0usize;
    let mut deletions = 0usize;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => insertions += 1,
            similar::ChangeTag::Delete => deletions += 1,
            similar::ChangeTag::Equal => {}
        }
    }

    let unified = diff
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{label}"), &format!("b/{label}"))
        .to_string();

    FileDiff {
        path,
        unified,
        insertions,
        deletions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_multi_cursor_edits_without_offset_drift() {
        let mut buf = StringBuffer::new("let a = 1;\nlet b = 2;\n");
        buf.apply_edits(vec![
            TextEdit {
                start_byte: 4,
                end_byte: 5,
                replacement: "alpha".into(),
            },
            TextEdit {
                start_byte: 15,
                end_byte: 16,
                replacement: "beta".into(),
            },
        ]);
        assert_eq!(buf.text(), "let alpha = 1;\nlet beta = 2;\n");
    }

    #[test]
    fn computes_unified_diff_with_line_counts() {
        let old = "fn main() {\n    println!(\"old\");\n}\n";
        let new = "fn main() {\n    println!(\"new\");\n    println!(\"more\");\n}\n";
        let diff = compute_unified_diff("src/main.rs", old, new);

        assert_eq!(diff.insertions, 2);
        assert_eq!(diff.deletions, 1);
        assert!(diff.unified.contains("--- a/src/main.rs"));
        assert!(diff.unified.contains("+++ b/src/main.rs"));
        assert!(diff.unified.contains("-    println!(\"old\");"));
        assert!(diff.unified.contains("+    println!(\"more\");"));
    }
}
