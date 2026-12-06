//! Isolated OS-specific boundary for GoDeep (Rule #2).
//!
//! All core crates stay 100% OS-agnostic; only this tiny module handles
//! macOS / Windows / Linux shell defaults, shortcut labels, native folder
//! picking, smart per-language Run commands, and workspace state paths.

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

/// Resolve a smart 1-click Run command for the active file based on extension & workspace.
pub fn run_command_for_file(rel_path: &str, workspace_root: &Path) -> Option<String> {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    let quoted = format!("\"{}\"", rel_path.replace('"', "\\\""));

    match ext.as_str() {
        "py" => {
            if cfg!(target_os = "windows") {
                Some(format!("python {quoted}"))
            } else {
                Some(format!("python3 {quoted}"))
            }
        }
        "rs" => {
            if workspace_root.join("Cargo.toml").is_file() {
                Some("cargo run".to_string())
            } else {
                Some(format!("rustc {quoted}"))
            }
        }
        "js" | "mjs" | "cjs" => Some(format!("node {quoted}")),
        "ts" | "tsx" => Some(format!("npx tsx {quoted}")),
        "go" => Some(format!("go run {quoted}")),
        "ps1" => Some(format!("powershell -ExecutionPolicy Bypass -File {quoted}")),
        "sh" => Some(format!("bash {quoted}")),
        "rb" => Some(format!("ruby {quoted}")),
        _ => None,
    }
}

/// Open the host OS's native folder picker dialog (zero extra GUI crate dependencies).
/// Returns `Ok(Some(path))` if a folder was selected, `Ok(None)` if canceled.
pub async fn pick_directory_dialog(initial_dir: &Path) -> Result<Option<PathBuf>, String> {
    #[cfg(target_os = "windows")]
    {
        let start = initial_dir.display().to_string().replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
             $d.Description = 'Select GoDeep Workspace Folder'; \
             $d.SelectedPath = '{start}'; \
             $d.ShowNewFolderButton = $true; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ Write-Output $d.SelectedPath }}"
        );
        let output = tokio::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-STA", "-Command", &script])
            .output()
            .await
            .map_err(|e| format!("folder dialog failed: {e}"))?;
        let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if picked.is_empty() {
            Ok(None)
        } else {
            Ok(Some(PathBuf::from(picked)))
        }
    }

    #[cfg(target_os = "macos")]
    {
        let _ = initial_dir;
        let output = tokio::process::Command::new("osascript")
            .args([
                "-e",
                "POSIX path of (choose folder with prompt \"Select GoDeep Workspace Folder\")",
            ])
            .output()
            .await
            .map_err(|e| format!("macOS folder dialog failed: {e}"))?;
        if !output.status.success() {
            return Ok(None);
        }
        let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if picked.is_empty() {
            Ok(None)
        } else {
            Ok(Some(PathBuf::from(picked)))
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let start = initial_dir.display().to_string();
        let output = tokio::process::Command::new("zenity")
            .args([
                "--file-selection",
                "--directory",
                "--title=Select GoDeep Workspace Folder",
                &format!("--filename={start}/"),
            ])
            .output()
            .await
            .map_err(|e| format!("Linux folder dialog requires zenity: {e}"))?;
        if !output.status.success() {
            return Ok(None);
        }
        let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if picked.is_empty() {
            Ok(None)
        } else {
            Ok(Some(PathBuf::from(picked)))
        }
    }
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

    #[test]
    fn resolves_run_commands_by_file_extension() {
        let dummy = Path::new(".");
        let py = run_command_for_file("Pgm1.py", dummy).expect("python runnable");
        assert!(py.contains("Pgm1.py"));
        assert_eq!(
            run_command_for_file("src/app.js", dummy).as_deref(),
            Some("node \"src/app.js\"")
        );
        assert_eq!(
            run_command_for_file("main.go", dummy).as_deref(),
            Some("go run \"main.go\"")
        );
        assert!(run_command_for_file("notes.txt", dummy).is_none());
    }
}
