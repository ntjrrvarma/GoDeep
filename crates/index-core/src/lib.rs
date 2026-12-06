//! Incremental codebase indexer using `blake3` Merkle-tree file hashing,
//! multi-language structural symbol extraction, and `.gitignore`-aware lexical search.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum file size indexed in memory (2 MiB) to skip large blobs/artifacts.
const MAX_INDEXED_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Errors raised during indexing or lexical search.
#[derive(Debug, Error)]
pub enum IndexError {
    #[error("workspace root does not exist or is not a directory: {0}")]
    InvalidRoot(PathBuf),
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid search pattern `{pattern}`: {message}")]
    InvalidPattern { pattern: String, message: String },
}

/// 32-byte `blake3` digest used for file leaves and the workspace Merkle root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContentHash(pub [u8; 32]);

impl ContentHash {
    pub fn from_bytes(data: &[u8]) -> Self {
        Self(*blake3::hash(data).as_bytes())
    }

    pub fn to_hex(&self) -> String {
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            use fmt::Write as _;
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Structural kind of an extracted code symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SymbolKind {
    Function,
    Struct,
    Enum,
    Trait,
    Impl,
    Class,
    Interface,
    Type,
}

/// A structural code symbol extracted from an indexed source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolChunk {
    pub path: PathBuf,
    pub kind: SymbolKind,
    pub symbol_name: String,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
}

/// Metadata stored per indexed file inside the workspace Merkle index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedFile {
    pub path: PathBuf,
    pub hash: ContentHash,
    pub size_bytes: u64,
    pub symbols: Vec<SymbolChunk>,
}

/// Incremental diff summary returned by [`WorkspaceIndex::refresh`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexDelta {
    pub added: Vec<PathBuf>,
    pub modified: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub root_hash: ContentHash,
}

/// Lexical search hit returned by [`WorkspaceIndex::search_lexical`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub preview: String,
}

/// Trait contract for codebase indexers.
pub trait CodebaseIndexer {
    fn reindex_workspace(&mut self, root: &Path) -> Result<usize, IndexError>;
    fn search_lexical(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, IndexError>;
}

/// In-memory incremental Merkle-tree workspace index.
#[derive(Debug, Clone)]
pub struct WorkspaceIndex {
    root: PathBuf,
    files: BTreeMap<PathBuf, IndexedFile>,
    root_hash: ContentHash,
}

impl WorkspaceIndex {
    /// Build a fresh index for `root`, respecting `.gitignore`.
    pub fn build(root: &Path) -> Result<Self, IndexError> {
        if !root.is_dir() {
            return Err(IndexError::InvalidRoot(root.to_path_buf()));
        }
        let mut index = Self {
            root: root.to_path_buf(),
            files: BTreeMap::new(),
            root_hash: ContentHash([0u8; 32]),
        };
        index.refresh()?;
        Ok(index)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn root_hash(&self) -> ContentHash {
        self.root_hash
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn symbol_count(&self) -> usize {
        self.files.values().map(|f| f.symbols.len()).sum()
    }

    /// Return all indexed relative file paths in deterministic sorted order.
    pub fn list_files(&self) -> Vec<&Path> {
        self.files.keys().map(PathBuf::as_path).collect()
    }

    pub fn get_file(&self, rel_path: &Path) -> Option<&IndexedFile> {
        self.files.get(rel_path)
    }

    /// Incrementally re-hash files and re-extract symbols only for added/modified files.
    pub fn refresh(&mut self) -> Result<IndexDelta, IndexError> {
        let mut seen = BTreeSet::new();
        let mut added = Vec::new();
        let mut modified = Vec::new();

        let walker = WalkBuilder::new(&self.root)
            .hidden(false)
            .require_git(false)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .filter_entry(|entry| !is_ignored_dir(entry.path()))
            .build();

        for result in walker {
            let Ok(entry) = result else {
                continue;
            };
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let full_path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() > MAX_INDEXED_FILE_BYTES {
                continue;
            }

            let Ok(rel_raw) = full_path.strip_prefix(&self.root) else {
                continue;
            };
            let rel = normalize_rel_path(rel_raw);

            let bytes = fs::read(full_path).map_err(|source| IndexError::Io {
                path: full_path.to_path_buf(),
                source,
            })?;
            // Skip binary files (NUL byte heuristic in first 8 KiB).
            if bytes.iter().take(8192).any(|&b| b == 0) {
                continue;
            }

            let hash = ContentHash::from_bytes(&bytes);
            seen.insert(rel.clone());

            match self.files.get(&rel) {
                Some(existing) if existing.hash == hash => {}
                existing_opt => {
                    let is_mod = existing_opt.is_some();
                    let text = String::from_utf8_lossy(&bytes);
                    let symbols = extract_symbols(&rel, &text);
                    self.files.insert(
                        rel.clone(),
                        IndexedFile {
                            path: rel.clone(),
                            hash,
                            size_bytes: meta.len(),
                            symbols,
                        },
                    );
                    if is_mod {
                        modified.push(rel);
                    } else {
                        added.push(rel);
                    }
                }
            }
        }

        let removed: Vec<PathBuf> = self
            .files
            .keys()
            .filter(|k| !seen.contains(*k))
            .cloned()
            .collect();
        for path in &removed {
            self.files.remove(path);
        }

        added.sort();
        modified.sort();
        let mut removed_sorted = removed;
        removed_sorted.sort();

        self.root_hash = compute_merkle_root(&self.files);

        Ok(IndexDelta {
            added,
            modified,
            removed: removed_sorted,
            root_hash: self.root_hash,
        })
    }

    /// Perform fast regex/literal lexical search across indexed text files.
    pub fn search_lexical_opts(
        &self,
        query: &str,
        case_insensitive: bool,
        limit: usize,
    ) -> Result<Vec<SearchHit>, IndexError> {
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        let regex = RegexBuilder::new(query)
            .case_insensitive(case_insensitive)
            .build()
            .map_err(|e| IndexError::InvalidPattern {
                pattern: query.to_string(),
                message: e.to_string(),
            })?;

        let mut hits = Vec::new();
        for rel_path in self.files.keys() {
            if hits.len() >= limit {
                break;
            }
            let full_path = self.root.join(rel_path);
            let Ok(content) = fs::read_to_string(&full_path) else {
                continue;
            };
            for (idx, line) in content.lines().enumerate() {
                if let Some(m) = regex.find(line) {
                    hits.push(SearchHit {
                        path: rel_path.clone(),
                        line: idx + 1,
                        column: m.start() + 1,
                        preview: line.trim().to_string(),
                    });
                    if hits.len() >= limit {
                        break;
                    }
                }
            }
        }

        Ok(hits)
    }

    /// Case-insensitive substring search across extracted code symbols.
    pub fn find_symbols(&self, query: &str, limit: usize) -> Vec<&SymbolChunk> {
        let needle = query.trim().to_ascii_lowercase();
        let mut results = Vec::new();
        for file in self.files.values() {
            for sym in &file.symbols {
                if needle.is_empty() || sym.symbol_name.to_ascii_lowercase().contains(&needle) {
                    results.push(sym);
                    if results.len() >= limit {
                        return results;
                    }
                }
            }
        }
        results
    }
}

impl CodebaseIndexer for WorkspaceIndex {
    fn reindex_workspace(&mut self, root: &Path) -> Result<usize, IndexError> {
        if self.root != root {
            self.root = root.to_path_buf();
            self.files.clear();
        }
        self.refresh()?;
        Ok(self.files.len())
    }

    fn search_lexical(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, IndexError> {
        self.search_lexical_opts(query, true, limit)
    }
}

fn is_ignored_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            matches!(
                name,
                ".git" | "target" | "node_modules" | ".godeep" | ".venv" | "dist"
            )
        })
}

fn normalize_rel_path(path: &Path) -> PathBuf {
    let normalized = path.to_string_lossy().replace('\\', "/");
    PathBuf::from(normalized)
}

fn compute_merkle_root(files: &BTreeMap<PathBuf, IndexedFile>) -> ContentHash {
    let mut hasher = blake3::Hasher::new();
    for (path, entry) in files {
        let path_str = path.to_string_lossy();
        hasher.update(path_str.as_bytes());
        hasher.update(&[0u8]);
        hasher.update(&entry.hash.0);
    }
    ContentHash(*hasher.finalize().as_bytes())
}

/// Extract structural symbols for Rust, TypeScript/JavaScript, Python, and Go files.
pub fn extract_symbols(rel_path: &Path, content: &str) -> Vec<SymbolChunk> {
    let ext = rel_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    let mut symbols = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }

        let extracted = match ext.as_str() {
            "rs" => parse_rust_symbol(trimmed),
            "ts" | "tsx" | "js" | "jsx" => parse_ts_symbol(trimmed),
            "py" => parse_python_symbol(trimmed),
            "go" => parse_go_symbol(trimmed),
            _ => None,
        };

        if let Some((kind, name)) = extracted {
            symbols.push(SymbolChunk {
                path: rel_path.to_path_buf(),
                kind,
                symbol_name: name,
                start_line: line_no,
                end_line: line_no,
                signature: trimmed.to_string(),
            });
        }
    }
    symbols
}

fn parse_rust_symbol(line: &str) -> Option<(SymbolKind, String)> {
    let s = strip_rust_visibility(line);
    let s = s
        .strip_prefix("async ")
        .or_else(|| s.strip_prefix("unsafe "))
        .or_else(|| s.strip_prefix("const "))
        .unwrap_or(s);

    if let Some(rest) = s.strip_prefix("fn ") {
        return first_ident(rest).map(|n| (SymbolKind::Function, n));
    }
    if let Some(rest) = s.strip_prefix("struct ") {
        return first_ident(rest).map(|n| (SymbolKind::Struct, n));
    }
    if let Some(rest) = s.strip_prefix("enum ") {
        return first_ident(rest).map(|n| (SymbolKind::Enum, n));
    }
    if let Some(rest) = s.strip_prefix("trait ") {
        return first_ident(rest).map(|n| (SymbolKind::Trait, n));
    }
    if let Some(rest) = s.strip_prefix("type ") {
        return first_ident(rest).map(|n| (SymbolKind::Type, n));
    }
    if let Some(rest) = s.strip_prefix("impl ") {
        let target = rest
            .split('{')
            .next()
            .unwrap_or(rest)
            .trim()
            .to_string();
        if !target.is_empty() {
            return Some((SymbolKind::Impl, target));
        }
    }
    None
}

fn strip_rust_visibility(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix("pub ") {
        return rest.trim_start();
    }
    if let Some((_, after)) = line.strip_prefix("pub(").and_then(|r| r.split_once(')')) {
        return after.trim_start();
    }
    line
}

fn parse_ts_symbol(line: &str) -> Option<(SymbolKind, String)> {
    let s = line
        .strip_prefix("export default ")
        .or_else(|| line.strip_prefix("export "))
        .unwrap_or(line);
    let s = s.strip_prefix("async ").unwrap_or(s);

    if let Some(rest) = s.strip_prefix("function ") {
        return first_ident(rest).map(|n| (SymbolKind::Function, n));
    }
    if let Some(rest) = s.strip_prefix("class ") {
        return first_ident(rest).map(|n| (SymbolKind::Class, n));
    }
    if let Some(rest) = s.strip_prefix("interface ") {
        return first_ident(rest).map(|n| (SymbolKind::Interface, n));
    }
    if let Some(rest) = s.strip_prefix("type ") {
        return first_ident(rest).map(|n| (SymbolKind::Type, n));
    }
    None
}

fn parse_python_symbol(line: &str) -> Option<(SymbolKind, String)> {
    let s = line.strip_prefix("async ").unwrap_or(line);
    if let Some(rest) = s.strip_prefix("def ") {
        return first_ident(rest).map(|n| (SymbolKind::Function, n));
    }
    if let Some(rest) = s.strip_prefix("class ") {
        return first_ident(rest).map(|n| (SymbolKind::Class, n));
    }
    None
}

fn parse_go_symbol(line: &str) -> Option<(SymbolKind, String)> {
    if let Some(rest) = line.strip_prefix("func ") {
        let rest = if rest.starts_with('(') {
            rest.split_once(')').map(|(_, r)| r.trim_start()).unwrap_or(rest)
        } else {
            rest
        };
        return first_ident(rest).map(|n| (SymbolKind::Function, n));
    }
    if let Some(rest) = line.strip_prefix("type ") {
        return first_ident(rest).map(|n| (SymbolKind::Type, n));
    }
    None
}

fn first_ident(s: &str) -> Option<String> {
    let ident: String = s
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if ident.is_empty() {
        None
    } else {
        Some(ident)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("godeep_index_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn builds_merkle_index_and_detects_incremental_changes() {
        let root = make_temp_dir("merkle");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();

        let mut index = WorkspaceIndex::build(&root).expect("initial index");
        assert_eq!(index.file_count(), 1);
        let initial_hash = index.root_hash();

        // No-op refresh keeps identical Merkle root.
        let noop = index.refresh().unwrap();
        assert!(noop.added.is_empty());
        assert!(noop.modified.is_empty());
        assert!(noop.removed.is_empty());
        assert_eq!(noop.root_hash, initial_hash);

        // Modify existing file + add new file.
        fs::write(root.join("src/lib.rs"), "pub fn alpha() {}\npub struct Beta;\n").unwrap();
        fs::write(root.join("src/extra.py"), "def helper():\n    return 1\n").unwrap();

        let delta = index.refresh().unwrap();
        assert_eq!(delta.added, vec![PathBuf::from("src/extra.py")]);
        assert_eq!(delta.modified, vec![PathBuf::from("src/lib.rs")]);
        assert!(delta.removed.is_empty());
        assert_ne!(delta.root_hash, initial_hash);
        assert_eq!(index.symbol_count(), 3);

        // Remove file.
        fs::remove_file(root.join("src/extra.py")).unwrap();
        let del_delta = index.refresh().unwrap();
        assert_eq!(del_delta.removed, vec![PathBuf::from("src/extra.py")]);
        assert_eq!(index.file_count(), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn extracts_symbols_across_languages() {
        let rs = extract_symbols(
            Path::new("src/main.rs"),
            "pub async fn start_server() {}\npub(crate) struct AppState {}\nenum Mode { Fast }\n",
        );
        assert_eq!(rs.len(), 3);
        assert_eq!(rs[0].symbol_name, "start_server");
        assert_eq!(rs[1].symbol_name, "AppState");
        assert_eq!(rs[2].symbol_name, "Mode");

        let ts = extract_symbols(
            Path::new("web/app.ts"),
            "export interface Config {}\nexport async function boot() {}\n",
        );
        assert_eq!(ts.len(), 2);
        assert_eq!(ts[0].kind, SymbolKind::Interface);
        assert_eq!(ts[1].symbol_name, "boot");

        let go = extract_symbols(
            Path::new("cmd/main.go"),
            "type Engine struct{}\nfunc (e *Engine) Run() {}\n",
        );
        assert_eq!(go.len(), 2);
        assert_eq!(go[1].symbol_name, "Run");
    }

    #[test]
    fn searches_lexically_and_ignores_target_dir() {
        let root = make_temp_dir("search");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("src/router.rs"), "pub fn stream_tokens() {}\n").unwrap();
        fs::write(root.join("target/ignored.rs"), "stream_tokens\n").unwrap();

        let index = WorkspaceIndex::build(&root).unwrap();
        assert_eq!(index.file_count(), 1);

        let hits = index.search_lexical("STREAM_TOKENS", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, PathBuf::from("src/router.rs"));
        assert_eq!(hits[0].line, 1);

        let syms = index.find_symbols("stream", 10);
        assert_eq!(syms.len(), 1);
        assert_eq!(syms[0].symbol_name, "stream_tokens");

        let _ = fs::remove_dir_all(&root);
    }
}
