# GoDeep

A pure-Rust, GPU-accelerated AI IDE and organization-ready workspace licensed under **Apache-2.0**.

## Workspace Architecture

All business logic lives inside headless crates so `crates/ide-ui` remains thin and fast to compile.

### Core Crates
| Crate | Purpose | Status |
| --- | --- | --- |
| `crates/event-bus` | Typed pub/sub event bus & command registry | Skeleton |
| `crates/editor-core` | Multi-cursor text buffer & Myers unified diff engine (`similar`) | **Working + Unit Tests** |
| `crates/index-core` | `blake3` Merkle-tree file hashing, multi-language symbol extraction, `.gitignore`-aware lexical search | **Working + Unit Tests** |
| `crates/llm-router` | Unified async streaming client (Ollama, `llama.cpp`, OpenAI, Anthropic, Gemini) | **Working + Unit Tests** |
| `crates/agent-core` | ReAct tool-calling loop, sandboxed workspace tools, **`skill_loader`** (`AI_ECOSYSTEM_PLAYBOOK.md`, `AGENTS.md`, `.agents/skills/*/SKILL.md`) | **Working + Unit Tests** |
| `crates/ide-ui` | Portable `godeep` binary: embedded local **Portal IDE** (macOS & Windows) + ACP-style CLI, ready for Step 3 `gpui-ce` native shell | **Working + Unit Tests** |

---

## Using the Portable Portal IDE (macOS & Windows)

GoDeep compiles to a **single portable binary** (`godeep` on macOS, `godeep.exe` on Windows) with the Portal IDE and inbuilt **Andrej Karpathy Coding Discipline** rules embedded directly inside the executable:

```bash
# Launch the local Portal IDE and auto-open your browser (http://127.0.0.1:7700)
cargo run -p godeep-ide-ui -- portal --port 7700 --open

# Inspect workspace Merkle hash, platform shell, active rules, files, symbols, and skills
cargo run -p godeep-ide-ui -- status

# Run fast lexical search across your workspace
cargo run -p godeep-ide-ui -- search "LlmRouter"

# Run a headless ReAct agent turn (Ollama local or BYOK)
cargo run -p godeep-ide-ui -- ask "Summarize the workspace crates" --provider ollama --model qwen2.5-coder:7b
```

**Included in the Portable Portal IDE:**
- **Multi-Tab Editor:** Open multiple files with dirty indicators, line-number gutter, and `Cmd+S` (macOS) / `Ctrl+S` (Windows).
- **Integrated Terminal (`Cmd/Ctrl+\``):** Runs commands natively in PowerShell (Windows) or Zsh (macOS) via `crates/ide-ui/src/platform.rs`.
- **Live Streaming Agent Composer (SSE):** Streams tokens, tool calls, and color-coded unified diffs with **1-click Apply / Reject** buttons.
- **Inbuilt Karpathy Rules:** Always enforces *Think Before Coding, Simplicity First, Surgical Changes, and Goal-Driven Execution* (plus any `.agents/rules/*.md` files), inspectable from the top header badge.

### Future-Proof Hook Crates
| Crate | Purpose |
| --- | --- |
| `crates/lsp-client` | LSP diagnostics & agent auto-fix loops |
| `crates/mcp-host` | `.mcp.json` tool hosting & WASM plugin sandbox |
| `crates/org-pack` | Work email OIDC login, `org-pack.toml` policy bundles, offline `ed25519-dalek` seat checks |
| `crates/comms-suite` | `matrix-sdk` channels, `livekit` voice/screen-share huddles, email triage |

---

## Step-by-Step Build Instructions

### macOS (Apple Silicon & Intel)

1. **Install Xcode Command Line Tools** (provides the Clang linker and Metal SDK for future `gpui-ce` GPU rendering):
   ```zsh
   xcode-select --install
   ```
2. **Install Rust (`rustup`):**
   ```zsh
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source "$HOME/.cargo/env"
   rustc --version
   cargo --version
   ```
3. **Install `cargo-deny`:**
   ```zsh
   cargo install --locked cargo-deny
   ```
4. **Build, test, and verify licenses:**
   ```zsh
   cargo test --workspace
   cargo clippy --workspace --all-targets
   cargo deny check
   cargo run -p godeep-ide-ui
   ```

---

### Windows (x64 MSVC)

1. **Install MSVC C++ Build Tools** (required for the `x86_64-pc-windows-msvc` linker):
   ```powershell
   winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
   ```
   *(Alternatively, install **Build Tools for Visual Studio 2022** manually and select the **"Desktop development with C++"** workload.)*
2. **Install Rust (`rustup`), then close and reopen PowerShell:**
   ```powershell
   winget install Rustlang.Rustup
   rustc --version
   cargo --version
   ```
3. **Install `cargo-deny`:**
   ```powershell
   cargo install --locked cargo-deny
   ```
4. **Build, test, and verify licenses:**
   ```powershell
   cargo test --workspace
   cargo test -p godeep-llm-router -- --nocapture
   cargo test -p godeep-agent-core -- --nocapture
   cargo clippy --workspace --all-targets
   cargo deny check
   cargo run -p godeep-ide-ui
   ```

> **Cross-Platform Notes (`macOS` + `Windows`):**
> - **TLS:** `reqwest` uses `native-tls` — Apple `Security.framework` on macOS and Windows Schannel on Windows — both permissively licensed with zero OpenSSL build dependencies.
> - **Line Endings:** `.gitattributes` normalizes source files to `LF`, and both `LineFramer` (`llm-router`) and `skill_loader` (`agent-core`) handle `LF` and `CRLF` cleanly.
> - **License Policy (`deny.toml`):** Only permissive licenses (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`) are allowed; copyleft licenses (`GPL`, `AGPL`, `LGPL`) are rejected automatically.
