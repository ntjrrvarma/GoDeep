# GoDeep Portable IDE — User Guide (v1)

GoDeep is a single-binary, pure-Rust AI IDE and workspace assistant licensed under **Apache-2.0**. No installer, no Electron, no Node.js, and no Rust toolchain are required — copy the binary into any folder and run.

---

## 1. Quick Start

### Windows (PowerShell)
1. Unzip `godeep-x86_64-pc-windows-msvc.zip`.
2. Open PowerShell in the project folder you want to work on and launch the Portal IDE:
   ```powershell
   # Launch the local Portal IDE and open it in your browser
   C:\path\to\godeep.exe portal --open

   # Or target a specific project folder & port
   C:\path\to\godeep.exe portal --dir C:\path\to\your-project --port 7700 --open
   ```
   *(If Windows SmartScreen prompts on first run for an unsigned binary, click **More info → Run anyway**.)*

### macOS (Apple Silicon / Terminal)
1. Extract `godeep-aarch64-apple-darwin.tar.gz`:
   ```zsh
   tar -xzf godeep-aarch64-apple-darwin.tar.gz
   chmod +x ./godeep
   # Clear macOS Gatekeeper quarantine on unsigned portable builds (one-time)
   xattr -d com.apple.quarantine ./godeep 2>/dev/null || true
   ```
2. Run inside any project directory:
   ```zsh
   ./godeep portal --open
   ```

### Linux (x86_64)
```bash
tar -xzf godeep-x86_64-unknown-linux-gnu.tar.gz
chmod +x ./godeep
./godeep portal --open
```

*(If running on an older v0.1 build before `--open` was added, run `godeep portal` and open `http://127.0.0.1:7700` manually in your browser.)*

---

## 2. Using the Portal IDE (`http://127.0.0.1:7700`)

| Area | What You Can Do |
| --- | --- |
| **Workspace Files (Left)** | Browse & filter all `.gitignore`-respecting files indexed with `blake3` Merkle hashing. Click any file to open a new editor tab. |
| **Active Rules & Skills (Left)** | Shows the inbuilt **Andrej Karpathy Coding Discipline** rule (`karpathy-guidelines`) plus any `.agents/rules/*.md` and `.agents/skills/*/SKILL.md` in your repo. Click any rule badge to inspect it. |
| **Multi-Tab Editor (Center)** | Open multiple files simultaneously with unsaved indicators (`•`), line-number gutter, `Tab` indentation, and instant save with unified diff counts. |
| **Search Bar (Top)** | Fast regex + structural symbol search across Rust, TypeScript/JS, Python, and Go files. |
| **Integrated Terminal (Bottom)** | Executes commands inside your workspace using your native shell (`powershell.exe` on Windows, `/bin/zsh` on macOS) with `↑`/`↓` command history. |
| **Agent Composer (Right)** | Live SSE-streaming ReAct coding agent that reads files, searches symbols, and proposes color-coded unified diffs with **1-click Apply / Reject** buttons. |

### Keyboard Shortcuts
- **Save active file:** `Ctrl+S` (Windows/Linux) · `Cmd+S` (macOS)
- **Focus code & symbol search:** `Ctrl+K` (Windows/Linux) · `Cmd+K` (macOS)
- **Toggle integrated terminal:** ``Ctrl+` `` (Windows/Linux) · ``Cmd+` `` (macOS)

---

## 3. Connecting AI Providers (Local Free or BYOK)

GoDeep never routes your code or keys through third-party servers. Choose your provider right inside the **Agent Composer** panel or pass `--provider` on the CLI:

### Option A: Local Ollama (Free & Private)
1. Install Ollama and pull a coding model:
   ```bash
   ollama pull qwen2.5-coder:7b
   ```
2. In the Portal IDE, select **Ollama (Local)** and set model to `qwen2.5-coder:7b` (default endpoint `http://127.0.0.1:11434`).

### Option B: Local `llama.cpp` / vLLM (OpenAI-Compatible)
- Select **llama.cpp / Local OpenAI**, set Base URL (e.g. `http://127.0.0.1:8080/v1`), and enter your loaded model name.

### Option C: Bring Your Own Key (OpenAI, Anthropic, Gemini)
- **In Portal UI:** Pick the provider, enter the model name (e.g. `gpt-4o`, `claude-sonnet-4-5`, `gemini-2.5-pro`), and paste your API key (sent only to that provider; never stored on disk).
- **In Terminal CLI:** Export the corresponding environment variable once:
  - OpenAI: `OPENAI_API_KEY`
  - Anthropic: `ANTHROPIC_API_KEY`
  - Gemini: `GEMINI_API_KEY`

---

## 4. Inbuilt Karpathy Rules & Custom Workspace Context

Every GoDeep agent turn automatically enforces the inbuilt **Andrej Karpathy Coding Discipline**:
1. **Think Before Coding** — Verify existing code and surface trade-offs before editing.
2. **Simplicity First** — Prefer minimal, clean code and existing repo primitives over speculative abstractions.
3. **Surgical Changes** — Modify only the files and lines needed for the task.
4. **Goal-Driven Execution** — Verify with tests/checks before claiming completion.

GoDeep also automatically ingests optional project files when present in your workspace root:
- `AGENTS.md` — Project-specific instructions
- `.agents/rules/*.md` — Additional engineering rules
- `.agents/skills/*/SKILL.md` — Reusable domain skills
- `AI_ECOSYSTEM_PLAYBOOK.md` — Curated architecture & repo playbook

---

## 5. CLI Command Reference

```bash
# Show workspace Merkle hash, platform shell, active rules, skills, and symbol counts
godeep status [--dir <path>]

# Start the local Portal IDE web server (default port: 7700)
godeep portal [--port 7700] [--dir <path>] [--open]

# Compute full blake3 Merkle-tree index summary
godeep index [--dir <path>]

# Run fast .gitignore-aware regex lexical search
godeep search "<query>" [--dir <path>]

# Run a headless ReAct agent turn in your terminal (dry-run by default; add --apply to write edits)
godeep ask "<prompt>" --provider ollama --model qwen2.5-coder:7b [--dir <path>] [--apply]

# Show help
godeep --help
```

---

## 6. Troubleshooting

- **Port `7700` already in use:** Run `godeep portal --port 7701 --open`.
- **Ollama connection error:** Verify Ollama is running (`ollama list`) and reachable at `http://127.0.0.1:11434`.
- **Changes made outside GoDeep not showing up:** Click **Reindex** in the top-right header to refresh the `blake3` Merkle tree and reload skills/rules.
- **Keep GoDeep portable:** Add `/.godeep/` to your project's `.gitignore` if you keep local workspace state inside the repo.
