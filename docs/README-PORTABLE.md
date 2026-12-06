# GoDeep Portable — Zero-Install Usage Guide

GoDeep Portable is a single self-contained pure-Rust executable (~4 MB) licensed under **Apache-2.0**. No installer, no admin privileges, no Electron, and no Rust toolchain required — drop the binary anywhere (project folder, tools folder, or USB drive) and run.

---

## 1. Quick Start (Zero Install)

### Windows (`GoDeep-windows-x64-portable.zip`)
1. Extract `GoDeep-windows-x64-portable.zip`.
2. Double-click **`godeep.exe`** to open the native GPU desktop IDE, **or** launch from PowerShell inside any project folder:
   ```powershell
   # Open the native GPU desktop IDE in the current folder
   .\godeep.exe

   # Open a specific workspace folder
   .\godeep.exe --dir C:\path\to\your-project
   ```
   *(If Windows SmartScreen appears for an unsigned binary, click **More info → Run anyway**.)*

### macOS Apple Silicon (`GoDeep-macos-arm64-portable.tar.gz`)
1. Extract and allow execution once in Terminal:
   ```zsh
   tar -xzf GoDeep-macos-arm64-portable.tar.gz
   chmod +x ./godeep
   xattr -d com.apple.quarantine ./godeep 2>/dev/null || true
   ```
2. Launch inside any project folder:
   ```zsh
   ./godeep
   # Or target a specific folder:
   ./godeep --dir ~/Projects/my-app
   ```

### Linux (`GoDeep-linux-x64-portable.tar.gz`)
```bash
tar -xzf GoDeep-linux-x64-portable.tar.gz
chmod +x ./godeep
./godeep --dir /path/to/project
```

---

## 2. Portable Workspace State (`.godeep/`)
- GoDeep stores non-secret preferences (`config.json`: provider, model, base URL, open tabs) and 1-click Undo snapshots (`checkpoints/`) inside `<workspace>/.godeep/`.
- API keys are **never** written to disk (enter in the app's password field per session, or export `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, or `GEMINI_API_KEY` for CLI mode).
- Add `/.godeep/` to your project's `.gitignore` so local settings and checkpoints stay private.

---

## 3. Built-in Rules, Skills & Playbook Auto-Loading
When opened in any repository, GoDeep automatically enforces the inbuilt **Andrej Karpathy Coding Discipline** (*Think Before Coding, Simplicity First, Surgical Changes, Goal-Driven Execution*) and ingests:
- `AGENTS.md`
- `.agents/rules/*.md`
- `.agents/skills/*/SKILL.md`
- `AI_ECOSYSTEM_PLAYBOOK.md`

---

## 4. Headless CLI Commands (Included in the Same Binary)

```bash
# Inspect workspace blake3 Merkle hash, OS shell, active rules, skills, and symbol counts
godeep status [--dir <path>]

# Print full blake3 Merkle index digest
godeep index [--dir <path>]

# Fast .gitignore-aware regex search
godeep search "LlmRouter" [--dir <path>]

# Run an autonomous ReAct agent turn in your terminal
# (dry-run preview by default; add --verify for allowlisted build/test checks, --apply to write edits)
godeep ask "Summarize this repository" --provider ollama --model qwen2.5-coder:7b [--verify] [--apply]

# Help
godeep --help
```

### Desktop Shortcuts
- **Run active file (auto-saves & opens Terminal):** `F5`
- **New file:** `Cmd+N` (macOS) · `Ctrl+N` (Windows/Linux)
- **Save active file (auto-creates Undo checkpoint):** `Cmd+S` (macOS) · `Ctrl+S` (Windows/Linux)
- **Inline Edit:** `Cmd+I` (macOS) · `Ctrl+I` (Windows/Linux)
- **Toggle Integrated Terminal:** ``Cmd+` `` (macOS) · ``Ctrl+` `` (Windows/Linux)
