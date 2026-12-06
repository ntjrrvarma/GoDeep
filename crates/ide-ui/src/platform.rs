//! Isolated OS-specific boundary for GoDeep (Rule #2).
//!
//! All core crates stay 100% OS-agnostic; only this tiny module handles
//! macOS / Windows / Linux shell defaults, shortcut labels, and workspace state paths.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Host platform metadata exposed to the native GPU IDE shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformInfo {
    pub os: String,
    pub arch: String,
    pub primary_modifier: String,
    pub default_shell: String,
}

/// Detect the current operating system, keyboard modifier, and native shell.
pub fn detect_platform() -> PlatformInfo {
    let primary_modifier = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };

    PlatformInfo {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        primary_modifier: primary_modifier.to_string(),
        default_shell: default_shell_path(),
    }
}

/// Return the default interactive shell for this OS (`powershell.exe` on Windows,
/// `$SHELL` / `/bin/zsh` on macOS, `$SHELL` / `/bin/bash` on Linux).
pub fn default_shell_path() -> String {
    #[cfg(target_os = "windows")]
    {
        "powershell.exe".to_string()
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/zsh".to_string())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/bash".to_string())
    }
}

/// Build an OS-native `(program, args)` tuple to execute a single shell command.
pub fn shell_command(command: &str) -> (String, Vec<String>) {
    let shell = default_shell_path();

    #[cfg(target_os = "windows")]
    {
        (
            shell,
            vec![
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-Command".to_string(),
                command.to_string(),
            ],
        )
    }

    #[cfg(not(target_os = "windows"))]
    {
        (shell, vec!["-lc".to_string(), command.to_string()])
    }
}

/// Return the `.godeep` workspace state directory inside a workspace root.
pub fn workspace_state_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".godeep")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_platform_and_shell_command() {
        let info = detect_platform();
        assert!(!info.os.is_empty());
        assert!(!info.default_shell.is_empty());
        assert!(matches!(info.primary_modifier.as_str(), "Cmd" | "Ctrl"));

        let (prog, args) = shell_command("echo hello");
        assert_eq!(prog, info.default_shell);
        assert!(args.iter().any(|a| a == "echo hello"));
    }

    #[test]
    fn resolves_workspace_state_dir() {
        let dir = workspace_state_dir(Path::new("my-workspace"));
        assert_eq!(dir, PathBuf::from("my-workspace").join(".godeep"));
    }
}
