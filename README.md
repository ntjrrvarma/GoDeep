# GoDeep

A pure-Rust, GPU-accelerated native desktop AI IDE and organization-ready workspace licensed under **Apache-2.0**.

👉 **[Download Latest Release (`v0.1.0`) — macOS `.dmg`, Windows `.exe`, Linux `.tar.gz` & Portable Binaries](https://github.com/ntjrrvarma/GoDeep/releases/latest)**

![GoDeep Pure-Rust AI IDE — Self-hosting Rust code view, blake3 Merkle index, Ollama Agent Composer, and integrated terminal](./docs/screenshots/godeep-code-view.jpg)
*GoDeep editing its own Rust workspace (`crates/event-bus/src/lib.rs`, 45 files / 305 symbols indexed via `blake3`) with live Ollama model discovery and integrated terminal execution.*

<details>
<summary>More screenshots: Python execution in integrated terminal</summary>

![GoDeep Python execution in integrated terminal](./docs/screenshots/godeep-python-run.jpg)

</details>

## Workspace Architecture

All business logic lives inside headless crates so `crates/ide-ui` remains thin, fast to compile, and native on macOS, Windows, and Linux.

### Core Crates
| Crate | Purpose | Status |
| --- | --- | --- |
| `crates/event-bus` | Typed pub/sub event bus & command registry | Skeleton |
| `crates/editor-core` | Multi-cursor text buffer & Myers unified diff engine (`similar`) | **Working + Unit Tests** |
| `crates/index-core` | `blake3` Merkle-tree file hashing, multi-language symbol extraction, `.gitignore`-aware regex search | **Working + Unit Tests** |
| `crates/llm-router` | Unified async streaming client (Ollama + `/api/tags` auto-discovery, `llama.cpp`, OpenAI, Anthropic, Gemini) | **Working + Unit Tests** |
| `crates/agent-core` | ReAct tool-calling loop, inbuilt **Karpathy Coding Discipline** rules, rollback checkpoints, safe `run_check` self-verify, skill & playbook loader | **Working + Unit Tests** |
| `crates/ide-ui` | Native GPU desktop application (`eframe` / `egui`) with multi-tab editor, inline edit (`Cmd/Ctrl+I`), Git & Undo sidebar, integrated shell terminal, and live streaming Agent Composer | **Working Native Desktop App** |

### Future-Proof Hook Crates
| Crate | Purpose |
| --- | --- |
| `crates/lsp-client` | LSP diagnostics & agent auto-fix loops |
| `crates/mcp-host` | `.mcp.json` tool hosting & WASM plugin sandbox |
| `crates/org-pack` | Work email OIDC login, `org-pack.toml` policy bundles, offline `ed25519-dalek` seat checks |
| `crates/comms-suite` | `matrix-sdk` channels, `livekit` voice/screen-share huddles, email triage |

---

## Releases: Installable vs. Portable (macOS, Windows & Linux)

GoDeep provides **two separate release workflows** in GitHub Actions, each bundling its own dedicated user guide:

1. **Installable Desktop Apps** ([release-installer.yml](.github/workflows/release-installer.yml) · Guide: [docs/README-INSTALLABLE.md](docs/README-INSTALLABLE.md)):
   - **macOS (Apple Silicon):** `GoDeep-macos-arm64.dmg` (drag `GoDeep.app` into `/Applications`)
   - **Windows (x64):** `GoDeep-Setup-x64.exe` (Inno Setup wizard with Start Menu & optional Desktop shortcut)
   - **Linux (x64):** `GoDeep-linux-x64-installer.tar.gz` (`install.sh`)
2. **Portable Zero-Install Binaries** ([release-portable.yml](.github/workflows/release-portable.yml) · Guide: [docs/README-PORTABLE.md](docs/README-PORTABLE.md)):
   - **macOS (Apple Silicon):** `GoDeep-macos-arm64-portable.tar.gz`
   - **Windows (x64):** `GoDeep-windows-x64-portable.zip`
   - **Linux (x64):** `GoDeep-linux-x64-portable.tar.gz`

---

## Running GoDeep

```bash
# Launch the native GPU desktop IDE in the current folder
cargo run -p godeep-ide-ui

# Open a specific project directory in the desktop IDE
cargo run -p godeep-ide-ui -- --dir /path/to/project

# Headless CLI utilities
cargo run -p godeep-ide-ui -- status
cargo run -p godeep-ide-ui -- search "LlmRouter"
cargo run -p godeep-ide-ui -- ask "Summarize the workspace crates" --provider ollama --model qwen2.5-coder:7b
```

### Desktop Shortcuts
- **Save active file (auto-creates Undo checkpoint):** `Cmd+S` (macOS) · `Ctrl+S` (Windows/Linux)
- **Inline Edit (active file diff):** `Cmd+I` (macOS) · `Ctrl+I` (Windows/Linux)
- **Toggle Integrated Terminal:** ``Cmd+` `` (macOS) · ``Ctrl+` `` (Windows/Linux)

---

## Step-by-Step Local Build Instructions

### macOS (Apple Silicon & Intel)
```zsh
xcode-select --install
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
cargo install --locked cargo-deny
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo deny check
cargo run --release -p godeep-ide-ui
```

### Windows (x64 MSVC)
```powershell
winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
winget install Rustlang.Rustup
# Close and reopen PowerShell, then:
cargo install --locked cargo-deny
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo deny check
cargo run --release -p godeep-ide-ui
```

> **License Policy (`deny.toml`):** Only permissive licenses (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`, `Zlib`, `BSL-1.0`) are allowed; copyleft licenses (`GPL`, `AGPL`, `LGPL`, `SSPL`) are rejected automatically.
