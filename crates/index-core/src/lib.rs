//! Incremental codebase indexer using `blake3` Merkle-tree file hashing,
//! `tree-sitter` symbol chunking, and `ignore` + `grep` lexical search.

use std::path::{Path, PathBuf};

/// 32-byte content digest (intended for `blake3` Merkle nodes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentHash(pub [u8; 32]);

/// A semantic code chunk extracted via Tree-sitter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolChunk {
    pub path: PathBuf,
    pub symbol_name: String,
    pub start_line: usize,
    pub end_line: usize,
    pub content: String,
}

/// Lexical search match returned by `ignore` + `grep`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub path: PathBuf,
    pub line: usize,
    pub preview: String,
}

/// Incremental indexer contract implemented in future indexing patches.
pub trait CodebaseIndexer {
    fn reindex_workspace(&mut self, root: &Path) -> Result<usize, String>;
    fn search_lexical(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, String>;
}
