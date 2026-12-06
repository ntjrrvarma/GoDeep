# GoDeep Desktop IDE — Installation & User Guide

GoDeep is a pure-Rust, GPU-accelerated native AI IDE licensed under **Apache-2.0** (zero Electron, zero Node.js, ~4 MB native binary).

---

## 1. Installing GoDeep

### Windows (`GoDeep-Setup-x64.exe`)
1. Double-click **`GoDeep-Setup-x64.exe`**.
   - If Windows SmartScreen appears for an unsigned build, click **More info → Run anyway**.
2. Follow the setup wizard (choose install folder and optional Desktop shortcut).
3. Launch **GoDeep** from the **Start Menu** or Desktop icon.
4. To uninstall later, use **Windows Settings → Installed apps → GoDeep** or the **Uninstall GoDeep** shortcut in the Start Menu.

### macOS Apple Silicon (`GoDeep-macos-arm64.dmg`)
1. Open **`GoDeep-macos-arm64.dmg`** and drag **`GoDeep.app`** into **`Applications`**.
2. Because this build is not yet Apple-notarized, clear the quarantine attribute once in Terminal before first launch:
   ```zsh
   xattr -cr /Applications/GoDeep.app
   ```
3. Launch **GoDeep** from **Applications** or Spotlight (`Cmd+Space` → `GoDeep`).

### Linux (`GoDeep-linux-x64-installer.tar.gz`)
```bash
tar -xzf GoDeep-linux-x64-installer.tar.gz
chmod +x ./install.sh
./install.sh
```
Installs `godeep` into `~/.local/bin/godeep`.

---

## 2. Using the Native GPU IDE

1. **Open any project folder:** Enter or paste a folder path in the top bar and click **Open** (GoDeep immediately builds a `blake3` Merkle-tree index and loads `.agents/skills` + `AI_ECOSYSTEM_PLAYBOOK.md`).
2. **Edit with syntax highlighting:** Click files in the **Files** tab to open multi-tab editors with offline syntax highlighting (Rust, TS/JS, Python, Go, TOML, YAML, Markdown).
3. **Inline AI Edit (`Cmd/Ctrl+I`):** Press `Cmd+I` (macOS) or `Ctrl+I` (Windows/Linux) to open the inline edit bar for the active file and propose a targeted unified diff.
4. **Live Streaming Agent Composer (Right Panel):**
   - **Local Ollama (Free):** Select `ollama` and click **↻** to auto-detect your locally installed Ollama models (`ollama pull qwen2.5-coder:7b`).
   - **Local `llama.cpp` / vLLM:** Select `openai_compatible` and enter your `/v1` base URL.
   - **BYOK Cloud (OpenAI, Anthropic, Gemini):** Select your provider, enter a model name, and paste your API key (kept strictly in memory — never written to disk).
   - **Pin `@file` context:** Click **+ Pin Active File** to attach open files to the agent turn.
   - **Self-Verify (`run_check`):** Check **Self-verify** to let the agent run safe allowlisted build/test checks (`cargo test`, `cargo clippy`, `npm test`, `pytest`, `go test`) and auto-fix errors.
   - **1-Click Apply / Reject:** Review color-coded diffs and click **Apply** (automatically saves an Undo checkpoint first) or **Reject**.
5. **Git & Instant Rollback Checkpoints:**
   - Switch to the **Git** sidebar tab to inspect your current branch and changed files.
   - Switch to the **Undo** sidebar tab to restore any file to its exact pre-edit state in one click.
6. **Inbuilt Andrej Karpathy Coding Discipline:**
   - Click the green **`Karpathy Rules Active`** button in the top bar anytime to inspect the inbuilt engineering rules (and any `.agents/rules/*.md` files in your workspace).

---

## 3. Keyboard Shortcuts
- **Run active file (auto-saves & opens Terminal):** `F5`
- **New file:** `Cmd+N` (macOS) · `Ctrl+N` (Windows/Linux)
- **Save active file (auto-creates Undo checkpoint):** `Cmd+S` (macOS) · `Ctrl+S` (Windows/Linux)
- **Inline Edit (active file):** `Cmd+I` (macOS) · `Ctrl+I` (Windows/Linux)
- **Toggle Integrated Terminal:** ``Cmd+` `` (macOS) · ``Ctrl+` `` (Windows/Linux)
