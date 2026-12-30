//! Native Pure-Rust Extensions Marketplace (`v0.9`).
//!
//! Provides 1-click installation for MCP Servers (`.mcp.json`), Color Themes,
//! LSP Language Packs (PATH-checked + terminal installer), and Agent Skills
//! (`.agents/skills/<id>/SKILL.md`) without bundling Node.js or Electron.

use std::fs;
use std::path::Path;

use serde_json::{json, Map, Value};

use crate::theme::ThemeId;

/// Extension categories shown as filter tabs in the Marketplace sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionKind {
    McpServer,
    Theme,
    LanguageLsp,
    AgentSkill,
}

impl ExtensionKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::McpServer => "MCP",
            Self::Theme => "THEME",
            Self::LanguageLsp => "LSP",
            Self::AgentSkill => "SKILL",
        }
    }
}

/// Filter selection in the Marketplace UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarketplaceFilter {
    All,
    McpServers,
    Themes,
    Languages,
    Skills,
}

impl MarketplaceFilter {
    pub const ALL: &'static [MarketplaceFilter] = &[
        Self::All,
        Self::McpServers,
        Self::Themes,
        Self::Languages,
        Self::Skills,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::McpServers => "MCP",
            Self::Themes => "Themes",
            Self::Languages => "LSP",
            Self::Skills => "Skills",
        }
    }

    pub fn matches(self, kind: ExtensionKind) -> bool {
        match self {
            Self::All => true,
            Self::McpServers => kind == ExtensionKind::McpServer,
            Self::Themes => kind == ExtensionKind::Theme,
            Self::Languages => kind == ExtensionKind::LanguageLsp,
            Self::Skills => kind == ExtensionKind::AgentSkill,
        }
    }
}

/// Action payload describing how an extension installs or activates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionPayload {
    McpServer {
        server_key: &'static str,
        command: &'static str,
        args: &'static [&'static str],
    },
    Theme {
        theme: ThemeId,
    },
    LanguageLsp {
        binary: &'static str,
        install_cmd: &'static str,
    },
    AgentSkill {
        skill_dir: &'static str,
        skill_markdown: &'static str,
    },
}

/// Single catalog entry in the built-in GoDeep Marketplace.
#[derive(Debug, Clone)]
pub struct ExtensionEntry {
    pub id: &'static str,
    pub name: &'static str,
    pub author: &'static str,
    pub description: &'static str,
    pub kind: ExtensionKind,
    pub payload: ExtensionPayload,
}

/// Return the curated built-in GoDeep Marketplace catalog.
pub fn builtin_catalog() -> Vec<ExtensionEntry> {
    vec![
        // --- MCP Servers ---
        ExtensionEntry {
            id: "mcp-filesystem",
            name: "Filesystem MCP",
            author: "modelcontextprotocol",
            description: "Read, list, and inspect workspace files over standard stdio MCP.",
            kind: ExtensionKind::McpServer,
            payload: ExtensionPayload::McpServer {
                server_key: "filesystem",
                command: "npx",
                args: &["-y", "@modelcontextprotocol/server-filesystem", "."],
            },
        },
        ExtensionEntry {
            id: "mcp-context7",
            name: "Context7 Live Docs",
            author: "upstash",
            description: "Fetch up-to-date framework & crate documentation directly in Agent turns.",
            kind: ExtensionKind::McpServer,
            payload: ExtensionPayload::McpServer {
                server_key: "context7",
                command: "npx",
                args: &["-y", "@upstash/context7-mcp"],
            },
        },
        ExtensionEntry {
            id: "mcp-memory",
            name: "Knowledge Graph Memory",
            author: "modelcontextprotocol",
            description: "Persistent local entity/relation memory graph across Agent sessions.",
            kind: ExtensionKind::McpServer,
            payload: ExtensionPayload::McpServer {
                server_key: "memory",
                command: "npx",
                args: &["-y", "@modelcontextprotocol/server-memory"],
            },
        },
        ExtensionEntry {
            id: "mcp-fetch",
            name: "Web Fetch MCP",
            author: "modelcontextprotocol",
            description: "Retrieve and convert web documentation pages to clean Markdown.",
            kind: ExtensionKind::McpServer,
            payload: ExtensionPayload::McpServer {
                server_key: "fetch",
                command: "uvx",
                args: &["mcp-server-fetch"],
            },
        },
        // --- Color Themes ---
        ExtensionEntry {
            id: "theme-obsidian",
            name: "Obsidian Dark",
            author: "GoDeep",
            description: "Default Deep Obsidian canvas with luminous Electric Cyan accents.",
            kind: ExtensionKind::Theme,
            payload: ExtensionPayload::Theme {
                theme: ThemeId::Obsidian,
            },
        },
        ExtensionEntry {
            id: "theme-tokyo-night",
            name: "Tokyo Night",
            author: "GoDeep",
            description: "Deep indigo night palette inspired by Tokyo neon signage.",
            kind: ExtensionKind::Theme,
            payload: ExtensionPayload::Theme {
                theme: ThemeId::TokyoNight,
            },
        },
        ExtensionEntry {
            id: "theme-catppuccin",
            name: "Catppuccin Mocha",
            author: "GoDeep",
            description: "Soothing pastel-on-mocha dark palette for long coding sessions.",
            kind: ExtensionKind::Theme,
            payload: ExtensionPayload::Theme {
                theme: ThemeId::CatppuccinMocha,
            },
        },
        ExtensionEntry {
            id: "theme-nord",
            name: "Nord Frost",
            author: "GoDeep",
            description: "Arctic bluish-slate surfaces with crisp frost cyan highlights.",
            kind: ExtensionKind::Theme,
            payload: ExtensionPayload::Theme {
                theme: ThemeId::NordFrost,
            },
        },
        ExtensionEntry {
            id: "theme-gruvbox",
            name: "Gruvbox Dark",
            author: "GoDeep",
            description: "Warm retro charcoal canvas with Rust-orange and ochre accents.",
            kind: ExtensionKind::Theme,
            payload: ExtensionPayload::Theme {
                theme: ThemeId::GruvboxDark,
            },
        },
        ExtensionEntry {
            id: "theme-clean-light",
            name: "Clean Light",
            author: "GoDeep",
            description: "High-contrast crisp daylight theme for bright workspaces.",
            kind: ExtensionKind::Theme,
            payload: ExtensionPayload::Theme {
                theme: ThemeId::CleanLight,
            },
        },
        // --- LSP Language Packs ---
        ExtensionEntry {
            id: "lsp-rust",
            name: "Rust (rust-analyzer)",
            author: "rust-lang",
            description: "Real-time Rust compiler diagnostics, borrow-checker hints & auto-fix.",
            kind: ExtensionKind::LanguageLsp,
            payload: ExtensionPayload::LanguageLsp {
                binary: "rust-analyzer",
                install_cmd: "rustup component add rust-analyzer",
            },
        },
        ExtensionEntry {
            id: "lsp-python",
            name: "Python (Pyright)",
            author: "microsoft",
            description: "Fast static type checking and diagnostics for Python workspaces.",
            kind: ExtensionKind::LanguageLsp,
            payload: ExtensionPayload::LanguageLsp {
                binary: "pyright-langserver",
                install_cmd: "npm install -g pyright",
            },
        },
        ExtensionEntry {
            id: "lsp-typescript",
            name: "TypeScript & JS LSP",
            author: "typescript-language-server",
            description: "TypeScript/JavaScript diagnostics for React, Next.js & Node apps.",
            kind: ExtensionKind::LanguageLsp,
            payload: ExtensionPayload::LanguageLsp {
                binary: "typescript-language-server",
                install_cmd: "npm install -g typescript typescript-language-server",
            },
        },
        ExtensionEntry {
            id: "lsp-go",
            name: "Go (gopls)",
            author: "golang",
            description: "Official Go language server for instant compile & lint diagnostics.",
            kind: ExtensionKind::LanguageLsp,
            payload: ExtensionPayload::LanguageLsp {
                binary: "gopls",
                install_cmd: "go install golang.org/x/tools/gopls@latest",
            },
        },
        // --- Agent Skills ---
        ExtensionEntry {
            id: "skill-rust-reviewer",
            name: "Rust Safety & Clippy Coach",
            author: "GoDeep",
            description: "Injects zero-unwrap, borrowing, and clippy discipline into Agent turns.",
            kind: ExtensionKind::AgentSkill,
            payload: ExtensionPayload::AgentSkill {
                skill_dir: "rust-safety-coach",
                skill_markdown: "---\nname: rust-safety-coach\ndescription: Enforce idiomatic Rust error handling, zero unwrap in library code, and clean clippy passes.\n---\n\n# Rust Safety & Clippy Coach\n\n- Prefer `Result<T, E>` and `?` over `.unwrap()` or `.expect()` in production paths.\n- Keep structs modular and avoid cloning large buffers unnecessarily.\n- Verify changes with `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`.\n",
            },
        },
        ExtensionEntry {
            id: "skill-security-audit",
            name: "OWASP & Secret Guard",
            author: "GoDeep",
            description: "Audits diffs for hardcoded secrets, injection flaws, and unsafe paths.",
            kind: ExtensionKind::AgentSkill,
            payload: ExtensionPayload::AgentSkill {
                skill_dir: "owasp-secret-guard",
                skill_markdown: "---\nname: owasp-secret-guard\ndescription: Catch hardcoded credentials, path traversal, SQL/command injection, and unsafe deserialization.\n---\n\n# OWASP & Secret Guard\n\n- Never commit API keys, bearer tokens, or private keys.\n- Validate and canonicalize all user-supplied file paths against the workspace root.\n- Parameterize SQL queries and avoid unsanitized shell interpolation.\n",
            },
        },
        ExtensionEntry {
            id: "skill-python-tdd",
            name: "Python Clean Code & Pytest",
            author: "GoDeep",
            description: "Guides Agent to write typed Python 3.11+ functions with pytest coverage.",
            kind: ExtensionKind::AgentSkill,
            payload: ExtensionPayload::AgentSkill {
                skill_dir: "python-clean-tdd",
                skill_markdown: "---\nname: python-clean-tdd\ndescription: Enforce Python type hints, explicit exception handling, and pytest unit tests.\n---\n\n# Python Clean Code & Pytest\n\n- Add explicit type annotations to public functions.\n- Guard edge cases (division by zero, invalid input, missing files) explicitly.\n- Pair every non-trivial fix with a concise `pytest` test case.\n",
            },
        },
    ]
}

/// Check if an MCP server key is currently configured in `<workspace>/.mcp.json`.
pub fn is_mcp_server_installed(workspace_root: &Path, server_key: &str) -> bool {
    let path = workspace_root.join(".mcp.json");
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    val.get("mcpServers")
        .and_then(Value::as_object)
        .is_some_and(|m| m.contains_key(server_key))
}

/// Add or update an MCP server entry in `<workspace>/.mcp.json`.
pub fn install_mcp_server(
    workspace_root: &Path,
    server_key: &str,
    command: &str,
    args: &[&str],
) -> Result<(), String> {
    let path = workspace_root.join(".mcp.json");
    let mut root_obj: Map<String, Value> = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    let mut servers = root_obj
        .remove("mcpServers")
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    servers.insert(
        server_key.to_string(),
        json!({
            "command": command,
            "args": args,
        }),
    );
    root_obj.insert("mcpServers".to_string(), Value::Object(servers));

    let rendered = serde_json::to_string_pretty(&Value::Object(root_obj))
        .map_err(|e| format!("failed to serialize .mcp.json: {e}"))?;
    fs::write(&path, format!("{rendered}\n"))
        .map_err(|e| format!("failed to write .mcp.json: {e}"))
}

/// Remove an MCP server entry from `<workspace>/.mcp.json`.
pub fn uninstall_mcp_server(workspace_root: &Path, server_key: &str) -> Result<(), String> {
    let path = workspace_root.join(".mcp.json");
    let Ok(raw) = fs::read_to_string(&path) else {
        return Ok(());
    };
    let mut root_obj: Map<String, Value> = serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    if let Some(servers) = root_obj.get_mut("mcpServers").and_then(Value::as_object_mut) {
        servers.remove(server_key);
    }
    let rendered = serde_json::to_string_pretty(&Value::Object(root_obj))
        .map_err(|e| format!("failed to serialize .mcp.json: {e}"))?;
    fs::write(&path, format!("{rendered}\n"))
        .map_err(|e| format!("failed to write .mcp.json: {e}"))
}

/// Check if an Agent Skill is installed in `<workspace>/.agents/skills/<skill_dir>/SKILL.md`.
pub fn is_skill_installed(workspace_root: &Path, skill_dir: &str) -> bool {
    workspace_root
        .join(".agents")
        .join("skills")
        .join(skill_dir)
        .join("SKILL.md")
        .is_file()
}

/// Install an Agent Skill Markdown file into `<workspace>/.agents/skills/<skill_dir>/SKILL.md`.
pub fn install_agent_skill(
    workspace_root: &Path,
    skill_dir: &str,
    skill_markdown: &str,
) -> Result<(), String> {
    let dir = workspace_root.join(".agents").join("skills").join(skill_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("failed to create skill dir: {e}"))?;
    fs::write(dir.join("SKILL.md"), skill_markdown)
        .map_err(|e| format!("failed to write SKILL.md: {e}"))
}

/// Uninstall an Agent Skill directory from `<workspace>/.agents/skills/<skill_dir>`.
pub fn uninstall_agent_skill(workspace_root: &Path, skill_dir: &str) -> Result<(), String> {
    let dir = workspace_root.join(".agents").join("skills").join(skill_dir);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("failed to remove skill dir: {e}"))?;
    }
    Ok(())
}

/// Lightweight PATH check for LSP binaries (checks `.exe`/`.cmd` on Windows).
pub fn is_binary_on_path(binary: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        if dir.join(binary).is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            if dir.join(format!("{binary}.exe")).is_file()
                || dir.join(format!("{binary}.cmd")).is_file()
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_and_uninstalls_mcp_server_and_agent_skill() {
        let root = std::env::temp_dir().join(format!(
            "godeep_marketplace_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        assert!(!is_mcp_server_installed(&root, "context7"));
        install_mcp_server(&root, "context7", "npx", &["-y", "@upstash/context7-mcp"]).unwrap();
        assert!(is_mcp_server_installed(&root, "context7"));
        uninstall_mcp_server(&root, "context7").unwrap();
        assert!(!is_mcp_server_installed(&root, "context7"));

        let catalog = builtin_catalog();
        let skill = catalog
            .iter()
            .find(|e| e.id == "skill-rust-reviewer")
            .expect("built-in rust skill exists");
        if let ExtensionPayload::AgentSkill {
            skill_dir,
            skill_markdown,
        } = skill.payload
        {
            assert!(!is_skill_installed(&root, skill_dir));
            install_agent_skill(&root, skill_dir, skill_markdown).unwrap();
            assert!(is_skill_installed(&root, skill_dir));
            uninstall_agent_skill(&root, skill_dir).unwrap();
            assert!(!is_skill_installed(&root, skill_dir));
        } else {
            panic!("expected AgentSkill payload");
        }

        let _ = fs::remove_dir_all(&root);
    }
}
