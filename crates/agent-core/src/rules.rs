//! Inbuilt engineering rules (Andrej Karpathy Coding Discipline) and workspace
//! `.agents/rules/*.md` loader.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::skill_loader::SkillLoadError;

/// Canonical identifier for the inbuilt Karpathy coding discipline rule.
pub const KARPATHY_RULE_NAME: &str = "karpathy-guidelines";

/// Inbuilt Andrej Karpathy Coding Discipline injected into every GoDeep agent session.
pub const KARPATHY_DISCIPLINE_RULE: &str = r#"# Andrej Karpathy Coding Discipline (Inbuilt GoDeep Rule)

Follow these four core engineering principles on every coding task:

1. **Think Before Coding**
   - Never make silent assumptions when a requirement has multiple reasonable interpretations.
   - Surface trade-offs explicitly and verify existing code in the repository before modifying behavior.

2. **Simplicity First**
   - Follow the Decision Ladder: skip (YAGNI) -> reuse in repo -> stdlib/native platform -> existing dependency -> minimal clean code.
   - Write the minimum clean code needed to solve the problem; avoid speculative abstractions and unrequested flags.

3. **Surgical Changes**
   - Touch only the files and lines necessary to fulfill the request.
   - Preserve existing design tokens, comments, and crate/module boundaries.
   - Clean up any unused imports or variables introduced by your edits.

4. **Goal-Driven Execution**
   - Define clear, verifiable checks (unit tests, `cargo clippy`, `cargo test`, or targeted builds) and verify results before claiming completion."#;

/// Origin of a loaded engineering rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleSource {
    BuiltIn,
    Workspace(PathBuf),
}

/// An engineering rule injected into the GoDeep agent's system prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleDoc {
    pub name: String,
    pub source: RuleSource,
    pub content: String,
}

impl RuleDoc {
    pub fn builtin_karpathy() -> Self {
        Self {
            name: KARPATHY_RULE_NAME.to_string(),
            source: RuleSource::BuiltIn,
            content: KARPATHY_DISCIPLINE_RULE.to_string(),
        }
    }

    pub fn is_builtin(&self) -> bool {
        matches!(self.source, RuleSource::BuiltIn)
    }
}

/// Load the inbuilt Karpathy discipline rule plus any `.agents/rules/*.md` files
/// from `root`. If a workspace defines `karpathy-guidelines.md`, it extends/overrides
/// the inbuilt rule while keeping Karpathy discipline active.
pub fn load_rules(root: &Path) -> Result<Vec<RuleDoc>, SkillLoadError> {
    let mut rules = vec![RuleDoc::builtin_karpathy()];
    let rules_dir = root.join(".agents").join("rules");

    if !rules_dir.is_dir() {
        return Ok(rules);
    }

    let entries = fs::read_dir(&rules_dir).map_err(|source| SkillLoadError::Io {
        path: rules_dir.clone(),
        source,
    })?;

    let mut workspace_rules = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| SkillLoadError::Io {
            path: rules_dir.clone(),
            source,
        })?;
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("workspace-rule")
                .to_string();
            let raw = fs::read_to_string(&path).map_err(|source| SkillLoadError::Io {
                path: path.clone(),
                source,
            })?;
            let content = raw.trim_start_matches('\u{feff}').trim().to_string();
            if !content.is_empty() {
                workspace_rules.push(RuleDoc {
                    name,
                    source: RuleSource::Workspace(path),
                    content,
                });
            }
        }
    }

    workspace_rules.sort_by(|a, b| a.name.cmp(&b.name));

    for ws_rule in workspace_rules {
        if ws_rule.name == KARPATHY_RULE_NAME {
            rules[0] = ws_rule;
        } else {
            rules.push(ws_rule);
        }
    }

    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn includes_builtin_karpathy_rule_even_in_empty_workspace() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("godeep_rules_empty_{nanos}"));
        fs::create_dir_all(&root).unwrap();

        let rules = load_rules(&root).expect("rules load");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].name, KARPATHY_RULE_NAME);
        assert!(rules[0].is_builtin());
        assert!(rules[0].content.contains("Think Before Coding"));
        assert!(rules[0].content.contains("Simplicity First"));
        assert!(rules[0].content.contains("Surgical Changes"));
        assert!(rules[0].content.contains("Goal-Driven Execution"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn loads_additional_workspace_rules_alongside_builtin_karpathy() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("godeep_rules_ws_{nanos}"));
        let rules_dir = root.join(".agents").join("rules");
        fs::create_dir_all(&rules_dir).unwrap();
        fs::write(rules_dir.join("security.md"), "# Security\nNever log API keys.").unwrap();

        let rules = load_rules(&root).expect("rules load");
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].name, KARPATHY_RULE_NAME);
        assert!(rules[0].is_builtin());
        assert_eq!(rules[1].name, "security");
        assert!(!rules[1].is_builtin());

        let _ = fs::remove_dir_all(&root);
    }
}
