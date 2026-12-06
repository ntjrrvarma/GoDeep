//! Lightweight portable rollback checkpoints stored under `<workspace>/.godeep/checkpoints/`.
//!
//! Captures a file's pre-edit state before Agent Composer or Portal IDE writes,
//! enabling instant 1-click Undo/Rollback on both macOS and Windows with zero external deps.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::react::{resolve_safe_path, AgentError};

const MAX_RETAINED_CHECKPOINTS: usize = 40;
static CHECKPOINT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Snapshot of a single file immediately prior to a mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRecord {
    pub id: String,
    pub created_unix: u64,
    pub label: String,
    pub path: String,
    pub existed: bool,
    pub previous_content: Option<String>,
}

/// Portable file-backed checkpoint store scoped to a workspace root.
#[derive(Debug, Clone)]
pub struct CheckpointStore {
    root: PathBuf,
    dir: PathBuf,
}

impl CheckpointStore {
    pub fn new(workspace_root: &Path) -> Self {
        let dir = workspace_root.join(".godeep").join("checkpoints");
        Self {
            root: workspace_root.to_path_buf(),
            dir,
        }
    }

    /// Capture the current state of `rel_path` before modifying it.
    pub fn capture_before_write(
        &self,
        rel_path: &str,
        label: impl Into<String>,
    ) -> Result<CheckpointRecord, AgentError> {
        let full = resolve_safe_path(&self.root, rel_path)?;
        let (existed, previous_content) = if full.is_file() {
            let text = fs::read_to_string(&full)
                .map_err(|e| AgentError::Tool(format!("checkpoint read failed: {e}")))?;
            (true, Some(text))
        } else {
            (false, None)
        };

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let seq = CHECKPOINT_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("cp_{now}_{nanos:09}_{seq}");

        let record = CheckpointRecord {
            id: id.clone(),
            created_unix: now,
            label: label.into(),
            path: rel_path.replace('\\', "/"),
            existed,
            previous_content,
        };

        fs::create_dir_all(&self.dir)
            .map_err(|e| AgentError::Tool(format!("failed to create checkpoints dir: {e}")))?;
        let file_path = self.dir.join(format!("{id}.json"));
        let json = serde_json::to_string_pretty(&record)
            .map_err(|e| AgentError::Tool(format!("failed to serialize checkpoint: {e}")))?;
        fs::write(&file_path, json)
            .map_err(|e| AgentError::Tool(format!("failed to write checkpoint: {e}")))?;

        self.prune_old();
        Ok(record)
    }

    /// Return all saved checkpoints sorted newest-first.
    pub fn list(&self) -> Vec<CheckpointRecord> {
        if !self.dir.is_dir() {
            return Vec::new();
        }
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };

        let mut records = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let is_json = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext == "json");
            if !is_json {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            if let Ok(rec) = serde_json::from_str::<CheckpointRecord>(&raw) {
                records.push(rec);
            }
        }

        records.sort_by(|a, b| b.id.cmp(&a.id));
        records
    }

    /// Restore the workspace file to the exact state captured by checkpoint `id`.
    pub fn restore(&self, id: &str) -> Result<CheckpointRecord, AgentError> {
        if id.contains('/') || id.contains('\\') || id.contains("..") {
            return Err(AgentError::PathTraversal(id.to_string()));
        }
        let file_path = self.dir.join(format!("{id}.json"));
        let raw = fs::read_to_string(&file_path)
            .map_err(|e| AgentError::Tool(format!("checkpoint `{id}` not found: {e}")))?;
        let record: CheckpointRecord = serde_json::from_str(&raw)
            .map_err(|e| AgentError::Tool(format!("corrupt checkpoint `{id}`: {e}")))?;

        let target = resolve_safe_path(&self.root, &record.path)?;
        if record.existed {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| AgentError::Tool(format!("mkdir failed during restore: {e}")))?;
            }
            let content = record.previous_content.as_deref().unwrap_or_default();
            fs::write(&target, content)
                .map_err(|e| AgentError::Tool(format!("failed to restore file: {e}")))?;
        } else if target.is_file() {
            fs::remove_file(&target)
                .map_err(|e| AgentError::Tool(format!("failed to remove new file on restore: {e}")))?;
        }

        Ok(record)
    }

    fn prune_old(&self) {
        let mut records = self.list();
        if records.len() <= MAX_RETAINED_CHECKPOINTS {
            return;
        }
        for stale in records.drain(MAX_RETAINED_CHECKPOINTS..) {
            let _ = fs::remove_file(self.dir.join(format!("{}.json", stale.id)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("godeep_cp_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn captures_and_restores_modified_and_newly_created_files() {
        let root = make_temp_dir("restore");
        let store = CheckpointStore::new(&root);
        fs::write(root.join("app.rs"), "fn v1() {}\n").unwrap();

        let cp1 = store
            .capture_before_write("app.rs", "Before agent edit")
            .expect("cp1 saved");
        fs::write(root.join("app.rs"), "fn broken() {}\n").unwrap();

        let cp2 = store
            .capture_before_write("brand_new.rs", "Before creating brand_new.rs")
            .expect("cp2 saved");
        fs::write(root.join("brand_new.rs"), "pub struct Temp;\n").unwrap();

        assert_eq!(store.list().len(), 2);

        store.restore(&cp1.id).expect("restore cp1");
        assert_eq!(fs::read_to_string(root.join("app.rs")).unwrap(), "fn v1() {}\n");

        store.restore(&cp2.id).expect("restore cp2");
        assert!(!root.join("brand_new.rs").exists());

        let _ = fs::remove_dir_all(&root);
    }
}
