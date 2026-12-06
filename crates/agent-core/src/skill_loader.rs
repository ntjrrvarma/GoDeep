//! Workspace instruction & skill loader for `AI_ECOSYSTEM_PLAYBOOK.md`,
//! `AGENTS.md`, and `.agents/skills/*/SKILL.md`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::rules::{load_rules, RuleDoc};

/// Errors raised while reading or parsing workspace skills and playbooks.
#[derive(Debug, Error)]
pub enum SkillLoadError {
    #[error("I/O error reading {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("skill file {path} is missing YAML frontmatter (`---`)")]
    MissingFrontmatter { path: PathBuf },
    #[error("skill file {path} is missing required frontmatter field `{field}`")]
    MissingField { path: PathBuf, field: &'static str },
}

/// Parsed representation of a single `.agents/skills/<name>/SKILL.md` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDoc {
    pub name: String,
    pub description: String,
    pub body: String,
    pub path: PathBuf,
}

/// A Markdown heading section extracted from `AI_ECOSYSTEM_PLAYBOOK.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybookSection {
    pub level: u8,
    pub heading: String,
    pub body: String,
}

/// Parsed representation of `AI_ECOSYSTEM_PLAYBOOK.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybookDoc {
    pub path: PathBuf,
    pub title: Option<String>,
    pub sections: Vec<PlaybookSection>,
    pub repo_references: Vec<String>,
}

/// Aggregated agent instructions discovered from a workspace root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceContext {
    pub root: PathBuf,
    pub rules: Vec<RuleDoc>,
    pub agents_md: Option<String>,
    pub playbook: Option<PlaybookDoc>,
    pub skills: Vec<SkillDoc>,
}

impl WorkspaceContext {
    /// Discover and parse inbuilt Karpathy rules, `.agents/rules/*.md`, `AGENTS.md`,
    /// `AI_ECOSYSTEM_PLAYBOOK.md`, and `.agents/skills/*/SKILL.md` under `root`.
    pub fn load(root: &Path) -> Result<Self, SkillLoadError> {
        let rules = load_rules(root)?;

        let agents_path = root.join("AGENTS.md");
        let agents_md = if agents_path.is_file() {
            Some(read_to_string(&agents_path)?)
        } else {
            None
        };

        let playbook_path = root.join("AI_ECOSYSTEM_PLAYBOOK.md");
        let playbook = if playbook_path.is_file() {
            let content = read_to_string(&playbook_path)?;
            Some(parse_playbook_markdown(&content, playbook_path))
        } else {
            None
        };

        let skills = load_skills_dir(&root.join(".agents").join("skills"))?;

        Ok(Self {
            root: root.to_path_buf(),
            rules,
            agents_md,
            playbook,
            skills,
        })
    }

    /// Render a concise system prompt combining inbuilt Karpathy rules,
    /// workspace instructions, and available skills.
    pub fn render_system_prompt(&self) -> String {
        let mut out = String::new();

        if !self.rules.is_empty() {
            for rule in &self.rules {
                out.push_str(rule.content.trim());
                out.push_str("\n\n");
            }
        }

        if let Some(agents) = &self.agents_md {
            out.push_str("# Workspace Instructions (AGENTS.md)\n");
            out.push_str(agents.trim());
            out.push_str("\n\n");
        }

        if !self.skills.is_empty() {
            out.push_str("# Available Skills\n");
            for skill in &self.skills {
                out.push_str(&format!("- **{}**: {}\n", skill.name, skill.description));
            }
            out.push('\n');
        }

        if let Some(playbook) = &self.playbook {
            let title = playbook
                .title
                .as_deref()
                .unwrap_or("AI Ecosystem Playbook");
            out.push_str(&format!(
                "# Playbook Reference: {} ({} sections, {} curated repos)\n",
                title,
                playbook.sections.len(),
                playbook.repo_references.len()
            ));
        }

        out.trim().to_string()
    }
}

/// Load all `SKILL.md` files from `<skills_dir>/*/SKILL.md`, sorted by skill name.
pub fn load_skills_dir(skills_dir: &Path) -> Result<Vec<SkillDoc>, SkillLoadError> {
    if !skills_dir.is_dir() {
        return Ok(Vec::new());
    }

    let entries = fs::read_dir(skills_dir).map_err(|source| SkillLoadError::Io {
        path: skills_dir.to_path_buf(),
        source,
    })?;

    let mut skills = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| SkillLoadError::Io {
            path: skills_dir.to_path_buf(),
            source,
        })?;
        let skill_file = entry.path().join("SKILL.md");
        if skill_file.is_file() {
            let raw = read_to_string(&skill_file)?;
            skills.push(parse_skill_markdown(&raw, skill_file)?);
        }
    }

    skills.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(skills)
}

/// Parse a `SKILL.md` document containing YAML frontmatter (`name`, `description`) and Markdown body.
pub fn parse_skill_markdown(content: &str, path: PathBuf) -> Result<SkillDoc, SkillLoadError> {
    let normalized = content.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut lines = normalized.lines();

    let first_line = lines.next().map(str::trim).unwrap_or_default();
    if first_line != "---" {
        return Err(SkillLoadError::MissingFrontmatter { path });
    }

    let mut frontmatter_lines = Vec::new();
    let mut found_closing = false;
    let mut body_lines = Vec::new();

    for line in lines {
        if !found_closing {
            if line.trim() == "---" {
                found_closing = true;
            } else {
                frontmatter_lines.push(line);
            }
        } else {
            body_lines.push(line);
        }
    }

    if !found_closing {
        return Err(SkillLoadError::MissingFrontmatter { path });
    }

    let fields = parse_simple_yaml_frontmatter(&frontmatter_lines);
    let name = fields
        .get("name")
        .cloned()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SkillLoadError::MissingField {
            path: path.clone(),
            field: "name",
        })?;
    let description = fields
        .get("description")
        .cloned()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SkillLoadError::MissingField {
            path: path.clone(),
            field: "description",
        })?;

    Ok(SkillDoc {
        name,
        description,
        body: body_lines.join("\n").trim().to_string(),
        path,
    })
}

/// Parse `AI_ECOSYSTEM_PLAYBOOK.md` into structured sections and deduplicated GitHub `owner/repo` links.
pub fn parse_playbook_markdown(content: &str, path: PathBuf) -> PlaybookDoc {
    let normalized = content.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut title = None;
    let mut sections: Vec<PlaybookSection> = Vec::new();
    let mut current_level: Option<u8> = None;
    let mut current_heading = String::new();
    let mut current_body = Vec::new();
    let mut in_code_fence = false;

    for line in normalized.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            current_body.push(line);
            continue;
        }

        if !in_code_fence {
            if let Some((level, heading)) = parse_markdown_heading(trimmed) {
                if level == 1 && title.is_none() {
                    title = Some(heading.to_string());
                }
                if let Some(prev_level) = current_level.take() {
                    sections.push(PlaybookSection {
                        level: prev_level,
                        heading: std::mem::take(&mut current_heading),
                        body: current_body.join("\n").trim().to_string(),
                    });
                    current_body.clear();
                }
                current_level = Some(level);
                current_heading = heading.to_string();
                continue;
            }
        }

        current_body.push(line);
    }

    if let Some(prev_level) = current_level {
        sections.push(PlaybookSection {
            level: prev_level,
            heading: current_heading,
            body: current_body.join("\n").trim().to_string(),
        });
    }

    let repo_references = extract_github_repos(&normalized);

    PlaybookDoc {
        path,
        title,
        sections,
        repo_references,
    }
}

fn read_to_string(path: &Path) -> Result<String, SkillLoadError> {
    fs::read_to_string(path).map_err(|source| SkillLoadError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn parse_simple_yaml_frontmatter(lines: &[&str]) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }

        let Some((raw_key, raw_val)) = line.split_once(':') else {
            i += 1;
            continue;
        };

        let key = raw_key.trim().to_string();
        let val = raw_val.trim();

        if matches!(val, ">" | ">-" | "|" | "|-") {
            let folded = val.starts_with('>');
            let mut block_lines = Vec::new();
            i += 1;
            while i < lines.len() {
                let next = lines[i];
                if next.starts_with(' ') || next.starts_with('\t') || next.trim().is_empty() {
                    block_lines.push(next.trim());
                    i += 1;
                } else {
                    break;
                }
            }
            let joined = if folded {
                block_lines
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                block_lines.join("\n").trim().to_string()
            };
            map.insert(key, joined);
        } else {
            map.insert(key, unquote(val));
            i += 1;
        }
    }

    map
}

fn unquote(s: &str) -> String {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        return s[1..s.len() - 1].to_string();
    }
    s.to_string()
}

fn parse_markdown_heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &line[hashes..];
    if !rest.starts_with(' ') {
        return None;
    }
    Some((hashes as u8, rest.trim()))
}

fn extract_github_repos(text: &str) -> Vec<String> {
    let mut repos = BTreeSet::new();
    let needle = "https://github.com/";
    let mut rest = text;

    while let Some(idx) = rest.find(needle) {
        rest = &rest[idx + needle.len()..];
        let end = rest
            .find(|c: char| {
                c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\'' | '`')
            })
            .unwrap_or(rest.len());
        let candidate = &rest[..end];
        let mut parts = candidate.split('/').filter(|p| !p.is_empty());
        if let (Some(owner), Some(repo)) = (parts.next(), parts.next()) {
            let clean_repo = repo
                .trim_end_matches(".git")
                .trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ':'));
            if !owner.is_empty() && !clean_repo.is_empty() {
                repos.insert(format!("{owner}/{clean_repo}"));
            }
        }
        rest = &rest[end..];
    }

    repos.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parses_folded_yaml_frontmatter_skill() {
        let raw = "---\nname: ecosystem-repo-advisor\ndescription: >-\n  Proactively recommends\n  open-source repos.\n---\n\n# Ecosystem Advisor\nUse this skill.";
        let doc = parse_skill_markdown(raw, PathBuf::from("SKILL.md")).expect("valid skill");

        assert_eq!(doc.name, "ecosystem-repo-advisor");
        assert_eq!(doc.description, "Proactively recommends open-source repos.");
        assert_eq!(doc.body, "# Ecosystem Advisor\nUse this skill.");
    }

    #[test]
    fn parses_single_line_frontmatter_and_crlf() {
        let raw = "\u{feff}---\r\nname: \"rust-audit\"\r\ndescription: 'Audit Cargo crates'\r\n---\r\nRun `cargo deny check`.";
        let doc = parse_skill_markdown(raw, PathBuf::from("SKILL.md")).expect("valid skill");

        assert_eq!(doc.name, "rust-audit");
        assert_eq!(doc.description, "Audit Cargo crates");
        assert_eq!(doc.body, "Run `cargo deny check`.");
    }

    #[test]
    fn rejects_skill_without_frontmatter_or_required_fields() {
        let err = parse_skill_markdown("# No frontmatter", PathBuf::from("SKILL.md"))
            .expect_err("must reject missing frontmatter");
        assert!(matches!(err, SkillLoadError::MissingFrontmatter { .. }));

        let missing_name = "---\ndescription: Missing name field\n---\nBody";
        let err = parse_skill_markdown(missing_name, PathBuf::from("SKILL.md"))
            .expect_err("must reject missing name");
        assert!(matches!(
            err,
            SkillLoadError::MissingField { field: "name", .. }
        ));
    }

    #[test]
    fn parses_playbook_sections_and_github_repo_links_ignoring_code_fences() {
        let md = "\
# AI Ecosystem Playbook

## Core Tools
- [CodeGraph](https://github.com/colbymchenry/codegraph)
- [Rune](https://github.com/anomalyco/rune)
- Duplicate: https://github.com/anomalyco/rune.git

```bash
# Not a markdown heading
echo hello
```

### Guardrails
Keep UI thin.
";
        let doc = parse_playbook_markdown(md, PathBuf::from("AI_ECOSYSTEM_PLAYBOOK.md"));

        assert_eq!(doc.title.as_deref(), Some("AI Ecosystem Playbook"));
        assert_eq!(doc.sections.len(), 3);
        assert_eq!(doc.sections[1].heading, "Core Tools");
        assert_eq!(doc.sections[2].heading, "Guardrails");
        assert_eq!(
            doc.repo_references,
            vec!["anomalyco/rune", "colbymchenry/codegraph"]
        );
    }

    #[test]
    fn loads_full_workspace_context_from_temp_directory() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("godeep_skill_loader_test_{unique}"));
        let skill_a = root.join(".agents").join("skills").join("alpha");
        let skill_b = root.join(".agents").join("skills").join("beta");
        fs::create_dir_all(&skill_a).unwrap();
        fs::create_dir_all(&skill_b).unwrap();

        fs::write(root.join("AGENTS.md"), "Always keep crates decoupled.").unwrap();
        fs::write(
            root.join("AI_ECOSYSTEM_PLAYBOOK.md"),
            "# Playbook\n\n## Agents\nSee https://github.com/garrytan/gbrain\n",
        )
        .unwrap();
        fs::write(
            skill_b.join("SKILL.md"),
            "---\nname: z-skill\ndescription: Second alphabetically\n---\nBody Z",
        )
        .unwrap();
        fs::write(
            skill_a.join("SKILL.md"),
            "---\nname: a-skill\ndescription: First alphabetically\n---\nBody A",
        )
        .unwrap();

        let ctx = WorkspaceContext::load(&root).expect("workspace loads");
        assert_eq!(ctx.agents_md.as_deref(), Some("Always keep crates decoupled."));
        assert_eq!(ctx.skills.len(), 2);
        assert_eq!(ctx.skills[0].name, "a-skill");
        assert_eq!(ctx.skills[1].name, "z-skill");
        assert_eq!(
            ctx.playbook.as_ref().unwrap().repo_references,
            vec!["garrytan/gbrain"]
        );

        let prompt = ctx.render_system_prompt();
        assert!(prompt.contains("Think Before Coding"));
        assert!(prompt.contains("Always keep crates decoupled."));
        assert!(prompt.contains("**a-skill**"));
        assert!(prompt.contains("1 curated repos"));

        let _ = fs::remove_dir_all(&root);
    }
}
