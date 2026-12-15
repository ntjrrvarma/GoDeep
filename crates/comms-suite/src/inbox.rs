//! Actionable Work Inbox & Triage Engine for GoDeep (`v0.7`).
//!
//! Aggregates actionable work emails, PR reviews, CI failures, and security alerts
//! from `.godeep/inbox.json` (synced by any external IMAP/REST/webhook bridge),
//! ranks them by priority, and formats 1-click prompts for GoDeep's Agent Composer.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Triage urgency level for an inbox item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxPriority {
    Urgent,
    High,
    Normal,
}

impl InboxPriority {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Urgent => "URGENT",
            Self::High => "HIGH",
            Self::Normal => "NORMAL",
        }
    }
}

/// Source category for an actionable work item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxCategory {
    CiFailure,
    SecurityAlert,
    PullRequest,
    WorkEmail,
}

impl InboxCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::CiFailure => "CI",
            Self::SecurityAlert => "SEC",
            Self::PullRequest => "PR",
            Self::WorkEmail => "MAIL",
        }
    }
}

/// A single actionable work item surfaced in GoDeep's Work Inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkInboxItem {
    pub id: String,
    pub sender: String,
    pub subject: String,
    #[serde(default)]
    pub body_preview: String,
    pub category: InboxCategory,
    pub priority: InboxPriority,
    #[serde(default)]
    pub related_path: Option<String>,
    #[serde(default)]
    pub resolved: bool,
}

/// Deterministically classify priority from subject and preview text.
pub fn triage_priority(subject: &str, body: &str) -> InboxPriority {
    let hay = format!("{} {}", subject.to_ascii_lowercase(), body.to_ascii_lowercase());
    const URGENT_TERMS: &[&str] = &[
        "urgent",
        "outage",
        "cve-",
        "security",
        "prod",
        "ci failed",
        "build failed",
        "crash",
        "panic",
    ];
    if URGENT_TERMS.iter().any(|t| hay.contains(t)) {
        return InboxPriority::Urgent;
    }
    const HIGH_TERMS: &[&str] = &["review", "pr #", "pull request", "blocked", "regression", "bug"];
    if HIGH_TERMS.iter().any(|t| hay.contains(t)) {
        return InboxPriority::High;
    }
    InboxPriority::Normal
}

/// Build a concise, actionable prompt to send directly to GoDeep's Agent Composer.
pub fn format_inbox_item_for_agent(item: &WorkInboxItem) -> String {
    let mut prompt = format!(
        "Triage and resolve this [{} / {}] work inbox item from `{}`:\nSubject: {}\nDetails: {}\n",
        item.priority.as_str(),
        item.category.as_str(),
        item.sender,
        item.subject,
        item.body_preview
    );
    if let Some(path) = &item.related_path {
        prompt.push_str(&format!("Related workspace file: `{path}`\n"));
    }
    prompt.push_str(
        "Inspect the relevant code, propose minimal surgical diffs if code changes are needed, or draft a concise technical reply.",
    );
    prompt
}

/// Persistent workspace-scoped Work Inbox backed by `.godeep/inbox.json`.
#[derive(Debug, Clone, Default)]
pub struct WorkInboxStore {
    items: Vec<WorkInboxItem>,
}

impl WorkInboxStore {
    pub fn load(workspace_root: &Path) -> Self {
        let path = inbox_file_path(workspace_root);
        let items = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<WorkInboxItem>>(&raw).ok())
            .unwrap_or_default();
        let mut store = Self { items };
        store.sort_by_priority();
        store
    }

    pub fn save(&self, workspace_root: &Path) -> Result<(), String> {
        let path = inbox_file_path(workspace_root);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(&self.items).map_err(|e| e.to_string())?;
        fs::write(&path, json).map_err(|e| e.to_string())
    }

    pub fn items(&self) -> &[WorkInboxItem] {
        &self.items
    }

    pub fn unresolved_count(&self) -> usize {
        self.items.iter().filter(|i| !i.resolved).count()
    }

    pub fn urgent_unresolved_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| !i.resolved && i.priority == InboxPriority::Urgent)
            .count()
    }

    pub fn add_item(&mut self, mut item: WorkInboxItem) {
        if item.id.trim().is_empty() {
            item.id = format!("inbox-{}", self.items.len() + 1);
        }
        self.items.push(item);
        self.sort_by_priority();
    }

    pub fn mark_resolved(&mut self, id: &str, resolved: bool) {
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            item.resolved = resolved;
        }
        self.sort_by_priority();
    }

    /// Populate starter triage examples for offline testing / demo.
    pub fn seed_samples(&mut self) {
        if !self.items.is_empty() {
            return;
        }
        self.add_item(WorkInboxItem {
            id: "ci-101".into(),
            sender: "github-actions@noreply".into(),
            subject: "CI failed on Windows release build".into(),
            body_preview: "Clippy reported an unused import in crates/ide-ui/src/app.rs.".into(),
            category: InboxCategory::CiFailure,
            priority: InboxPriority::Urgent,
            related_path: Some("crates/ide-ui/src/app.rs".into()),
            resolved: false,
        });
        self.add_item(WorkInboxItem {
            id: "pr-204".into(),
            sender: "teammate@acme.dev".into(),
            subject: "Review requested: PR #42 — MCP host timeouts".into(),
            body_preview: "Can we confirm 30s timeout is safe for slow local MCP tools?".into(),
            category: InboxCategory::PullRequest,
            priority: InboxPriority::High,
            related_path: Some("crates/mcp-host/src/client.rs".into()),
            resolved: false,
        });
    }

    fn sort_by_priority(&mut self) {
        self.items
            .sort_by_key(|item| (item.resolved, item.priority, item.id.clone()));
    }
}

fn inbox_file_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".godeep").join("inbox.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn classifies_priority_and_formats_agent_prompt() {
        assert_eq!(
            triage_priority("CI failed on main", "panic in test"),
            InboxPriority::Urgent
        );
        assert_eq!(
            triage_priority("PR #12 review requested", "looks good mostly"),
            InboxPriority::High
        );
        assert_eq!(
            triage_priority("Weekly sync notes", "see agenda"),
            InboxPriority::Normal
        );

        let item = WorkInboxItem {
            id: "1".into(),
            sender: "ci@acme.dev".into(),
            subject: "Build failed".into(),
            body_preview: "error[E0308] mismatched types".into(),
            category: InboxCategory::CiFailure,
            priority: InboxPriority::Urgent,
            related_path: Some("src/lib.rs".into()),
            resolved: false,
        };
        let prompt = format_inbox_item_for_agent(&item);
        assert!(prompt.contains("URGENT"));
        assert!(prompt.contains("src/lib.rs"));
    }

    #[test]
    fn persists_and_sorts_work_inbox_items() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("godeep_inbox_test_{nanos}"));
        fs::create_dir_all(&dir).unwrap();

        let mut store = WorkInboxStore::load(&dir);
        store.seed_samples();
        assert_eq!(store.unresolved_count(), 2);
        assert_eq!(store.urgent_unresolved_count(), 1);
        assert_eq!(store.items()[0].priority, InboxPriority::Urgent);

        store.mark_resolved("ci-101", true);
        assert_eq!(store.unresolved_count(), 1);
        store.save(&dir).expect("save inbox.json");

        let reloaded = WorkInboxStore::load(&dir);
        assert_eq!(reloaded.unresolved_count(), 1);
        assert_eq!(reloaded.items().len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }
}
