//! Native GPU-accelerated GoDeep desktop IDE built with `eframe` / `egui`.
//!
//! All indexing, diffing, LLM streaming, Karpathy rules, checkpoints, and ReAct
//! execution remain inside the headless workspace crates; this module renders
//! state at 60 FPS and dispatches async work to a background Tokio runtime.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Color32, RichText};
use godeep_agent_core::{
    resolve_safe_path, run_react_turn_with_events, ActiveFileContext, AgentEvent, AgentRunConfig,
    CheckpointRecord, CheckpointStore, ProposedEdit, WorkspaceContext,
};
use godeep_editor_core::compute_unified_diff;
use godeep_index_core::{CodebaseIndexer, SearchHit, SymbolChunk, WorkspaceIndex};
use godeep_llm_router::LlmRouter;
use tokio::process::Command;
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use crate::config::{resolve_provider_config, WorkspaceConfig};
use crate::platform::{self, PlatformInfo};

const BG_CANVAS: Color32 = Color32::from_rgb(12, 14, 18);
const BG_PANEL: Color32 = Color32::from_rgb(19, 23, 32);
const BG_CARD: Color32 = Color32::from_rgb(25, 31, 43);
const ACCENT: Color32 = Color32::from_rgb(56, 189, 248);
const GREEN: Color32 = Color32::from_rgb(52, 211, 153);
const AMBER: Color32 = Color32::from_rgb(251, 191, 36);
const RED: Color32 = Color32::from_rgb(248, 113, 113);
const MUTED: Color32 = Color32::from_rgb(139, 149, 167);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Files,
    Git,
    Checkpoints,
}

#[derive(Debug, Clone)]
struct EditorTab {
    path: String,
    content: String,
    saved_content: String,
}

impl EditorTab {
    fn is_dirty(&self) -> bool {
        self.content != self.saved_content
    }
}

#[derive(Debug, Clone)]
struct GitChangedFile {
    status: String,
    path: String,
}

#[derive(Debug, Clone)]
enum ComposerEntry {
    User(String),
    AssistantStream(String),
    ToolCall(String),
    ToolObservation(String),
    Diff {
        edit: ProposedEdit,
        decision: DiffDecision,
    },
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffDecision {
    Pending,
    Applied,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CreateTarget {
    File,
    Folder,
}

enum UiMessage {
    Agent(AgentEvent),
    AgentFinished { auto_applied: bool },
    OllamaModels { reachable: bool, models: Vec<String> },
    GitStatus {
        is_repo: bool,
        branch: String,
        changed: Vec<GitChangedFile>,
    },
    PickedDirectory(PathBuf),
    TerminalDone {
        stdout: String,
        stderr: String,
        exit_code: i32,
    },
}

/// Launch the native GPU-accelerated GoDeep desktop application.
pub fn run_desktop(initial_workspace: PathBuf) -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([960.0, 620.0])
            .with_title("GoDeep — Pure-Rust AI IDE"),
        ..Default::default()
    };

    eframe::run_native(
        "GoDeep",
        options,
        Box::new(move |cc| Ok(Box::new(GoDeepApp::new(cc, initial_workspace)))),
    )
    .map_err(|e| format!("failed to launch GoDeep desktop window: {e}"))
}

/// Main `eframe::App` state for the GoDeep native GPU IDE.
pub struct GoDeepApp {
    rt: Arc<Runtime>,
    tx: mpsc::UnboundedSender<UiMessage>,
    rx: mpsc::UnboundedReceiver<UiMessage>,

    platform: PlatformInfo,
    root: PathBuf,
    root_input: String,
    index: Option<WorkspaceIndex>,
    context: WorkspaceContext,
    config: WorkspaceConfig,
    status_banner: String,

    // Sidebar
    sidebar_tab: SidebarTab,
    file_filter: String,
    create_target: Option<CreateTarget>,
    create_path_input: String,
    git_is_repo: bool,
    git_branch: String,
    git_changed: Vec<GitChangedFile>,
    checkpoints: Vec<CheckpointRecord>,
    show_rules_modal: bool,

    // Multi-tab editor + inline edit
    tabs: Vec<EditorTab>,
    active_tab: Option<usize>,
    show_inline_bar: bool,
    inline_prompt: String,

    // Search drawer
    search_query: String,
    show_search_drawer: bool,
    search_hits: Vec<SearchHit>,
    search_symbols: Vec<SymbolChunk>,

    // Integrated terminal
    show_terminal: bool,
    terminal_input: String,
    terminal_output: String,
    terminal_running: bool,

    // Agent Composer
    api_key: String,
    auto_apply: bool,
    ollama_models: Vec<String>,
    ollama_reachable: Option<bool>,
    pinned_files: BTreeSet<String>,
    agent_prompt: String,
    agent_running: bool,
    agent_status: String,
    composer_log: Vec<ComposerEntry>,
}

impl GoDeepApp {
    fn new(cc: &eframe::CreationContext<'_>, root: PathBuf) -> Self {
        apply_obsidian_theme(&cc.egui_ctx);

        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to start Tokio runtime"),
        );
        let (tx, rx) = mpsc::unbounded_channel();

        let platform = platform::detect_platform();
        let config = WorkspaceConfig::load(&root);
        let index = WorkspaceIndex::build(&root).ok();
        let context = WorkspaceContext::load(&root).unwrap_or_else(|_| WorkspaceContext {
            root: root.clone(),
            rules: vec![godeep_agent_core::RuleDoc::builtin_karpathy()],
            agents_md: None,
            playbook: None,
            skills: Vec::new(),
        });
        let checkpoints = CheckpointStore::new(&root).list();

        let mut app = Self {
            rt,
            tx,
            rx,
            platform,
            root_input: root.display().to_string(),
            root: root.clone(),
            index,
            context,
            config: config.clone(),
            status_banner: "Ready".to_string(),
            sidebar_tab: SidebarTab::Files,
            file_filter: String::new(),
            create_target: None,
            create_path_input: String::new(),
            git_is_repo: false,
            git_branch: String::new(),
            git_changed: Vec::new(),
            checkpoints,
            show_rules_modal: false,
            tabs: Vec::new(),
            active_tab: None,
            show_inline_bar: false,
            inline_prompt: String::new(),
            search_query: String::new(),
            show_search_drawer: false,
            search_hits: Vec::new(),
            search_symbols: Vec::new(),
            show_terminal: false,
            terminal_input: String::new(),
            terminal_output:
                "Ready. Commands run natively in your workspace shell.\n".to_string(),
            terminal_running: false,
            api_key: String::new(),
            auto_apply: false,
            ollama_models: Vec::new(),
            ollama_reachable: None,
            pinned_files: BTreeSet::new(),
            agent_prompt: String::new(),
            agent_running: false,
            agent_status: "idle".to_string(),
            composer_log: vec![ComposerEntry::AssistantStream(
                "GoDeep Ready. Inbuilt Andrej Karpathy Coding Discipline is active on every turn. Ask to inspect code, search symbols, or propose 1-click unified diffs.".to_string(),
            )],
        };

        for path in config.open_tabs.iter().take(8) {
            app.open_file(path);
        }
        app.refresh_git_async(cc.egui_ctx.clone());
        app.detect_ollama_models_async(cc.egui_ctx.clone());
        app
    }

    fn persist_config(&mut self) {
        self.config.open_tabs = self.tabs.iter().map(|t| t.path.clone()).collect();
        let _ = self.config.save(&self.root);
    }

    fn switch_workspace(&mut self, new_root: PathBuf, ctx: &egui::Context) {
        if !new_root.is_dir() {
            self.status_banner = format!("Directory not found: {}", new_root.display());
            return;
        }
        self.root = new_root.clone();
        self.root_input = new_root.display().to_string();
        self.config = WorkspaceConfig::load(&new_root);
        self.index = WorkspaceIndex::build(&new_root).ok();
        self.context = WorkspaceContext::load(&new_root).unwrap_or_else(|_| WorkspaceContext {
            root: new_root.clone(),
            rules: vec![godeep_agent_core::RuleDoc::builtin_karpathy()],
            agents_md: None,
            playbook: None,
            skills: Vec::new(),
        });
        self.checkpoints = CheckpointStore::new(&new_root).list();
        self.tabs.clear();
        self.active_tab = None;
        self.pinned_files.clear();
        let open_tabs = self.config.open_tabs.clone();
        for p in open_tabs.iter().take(8) {
            self.open_file(p);
        }
        self.refresh_git_async(ctx.clone());
        self.status_banner = format!("Opened {}", self.root.display());
    }

    fn reindex_workspace(&mut self, ctx: &egui::Context) {
        match WorkspaceIndex::build(&self.root) {
            Ok(idx) => {
                self.status_banner = format!(
                    "Indexed {} files, {} symbols (blake3={})",
                    idx.file_count(),
                    idx.symbol_count(),
                    &idx.root_hash().to_hex()[..12]
                );
                self.index = Some(idx);
            }
            Err(err) => self.status_banner = format!("Index error: {err}"),
        }
        if let Ok(new_ctx) = WorkspaceContext::load(&self.root) {
            self.context = new_ctx;
        }
        self.checkpoints = CheckpointStore::new(&self.root).list();
        self.refresh_git_async(ctx.clone());
    }

    fn open_file(&mut self, rel_path: &str) {
        if let Some(pos) = self.tabs.iter().position(|t| t.path == rel_path) {
            self.active_tab = Some(pos);
            return;
        }
        let Ok(full) = resolve_safe_path(&self.root, rel_path) else {
            return;
        };
        let Ok(content) = fs::read_to_string(&full) else {
            return;
        };
        self.tabs.push(EditorTab {
            path: rel_path.replace('\\', "/"),
            saved_content: content.clone(),
            content,
        });
        self.active_tab = Some(self.tabs.len() - 1);
        self.persist_config();
    }

    fn reload_tab_if_open(&mut self, rel_path: &str) {
        let normalized = rel_path.replace('\\', "/");
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.path == normalized) {
            if let Ok(full) = resolve_safe_path(&self.root, &normalized) {
                if let Ok(content) = fs::read_to_string(&full) {
                    tab.content = content.clone();
                    tab.saved_content = content;
                }
            }
        }
    }

    fn save_active_tab(&mut self, ctx: &egui::Context) {
        let Some(idx) = self.active_tab else {
            return;
        };
        let Some(tab) = self.tabs.get(idx) else {
            return;
        };
        let path = tab.path.clone();
        let content = tab.content.clone();
        if self
            .write_file_with_checkpoint(&path, &content, &format!("Saved {path}"), ctx)
            .is_ok()
        {
            if let Some(t) = self.tabs.get_mut(idx) {
                t.saved_content = content;
            }
        }
    }

    fn write_file_with_checkpoint(
        &mut self,
        rel_path: &str,
        content: &str,
        label: &str,
        ctx: &egui::Context,
    ) -> Result<(), String> {
        let full = resolve_safe_path(&self.root, rel_path).map_err(|e| e.to_string())?;
        let old = fs::read_to_string(&full).unwrap_or_default();
        let diff = compute_unified_diff(rel_path, &old, content);

        if old != content {
            let store = CheckpointStore::new(&self.root);
            let _ = store.capture_before_write(rel_path, label);
        }
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&full, content).map_err(|e| e.to_string())?;

        if let Some(index) = &mut self.index {
            let _ = index.refresh();
        }
        self.checkpoints = CheckpointStore::new(&self.root).list();
        self.refresh_git_async(ctx.clone());
        self.reload_tab_if_open(rel_path);
        self.status_banner = format!(
            "Saved {} (+{}/-{})",
            rel_path, diff.insertions, diff.deletions
        );
        Ok(())
    }

    fn run_search(&mut self) {
        let q = self.search_query.trim();
        if q.is_empty() {
            self.show_search_drawer = false;
            return;
        }
        if let Some(index) = &self.index {
            self.search_hits = index.search_lexical(q, 50).unwrap_or_default();
            self.search_symbols = index.find_symbols(q, 25).into_iter().cloned().collect();
            self.show_search_drawer = true;
        }
    }

    fn refresh_git_async(&self, ctx: egui::Context) {
        let tx = self.tx.clone();
        let root = self.root.clone();
        self.rt.spawn(async move {
            let branch_out = Command::new("git")
                .args(["branch", "--show-current"])
                .current_dir(&root)
                .output()
                .await;
            let Ok(branch_out) = branch_out else {
                let _ = tx.send(UiMessage::GitStatus {
                    is_repo: false,
                    branch: String::new(),
                    changed: Vec::new(),
                });
                ctx.request_repaint();
                return;
            };
            if !branch_out.status.success() {
                let _ = tx.send(UiMessage::GitStatus {
                    is_repo: false,
                    branch: String::new(),
                    changed: Vec::new(),
                });
                ctx.request_repaint();
                return;
            }
            let branch = String::from_utf8_lossy(&branch_out.stdout)
                .trim()
                .to_string();
            let mut changed = Vec::new();
            if let Ok(out) = Command::new("git")
                .args(["status", "--porcelain"])
                .current_dir(&root)
                .output()
                .await
            {
                if out.status.success() {
                    for line in String::from_utf8_lossy(&out.stdout).lines() {
                        if line.len() >= 4 {
                            changed.push(GitChangedFile {
                                status: line[..2].trim().to_string(),
                                path: line[3..].trim().replace('\\', "/"),
                            });
                        }
                    }
                }
            }
            let _ = tx.send(UiMessage::GitStatus {
                is_repo: true,
                branch,
                changed,
            });
            ctx.request_repaint();
        });
    }

    fn detect_ollama_models_async(&self, ctx: egui::Context) {
        let tx = self.tx.clone();
        let base = if self.config.base_url.trim().is_empty() {
            "http://127.0.0.1:11434".to_string()
        } else {
            self.config.base_url.trim().to_string()
        };
        self.rt.spawn(async move {
            match LlmRouter::list_ollama_models(&base).await {
                Ok(models) => {
                    let _ = tx.send(UiMessage::OllamaModels {
                        reachable: true,
                        models,
                    });
                }
                Err(_) => {
                    let _ = tx.send(UiMessage::OllamaModels {
                        reachable: false,
                        models: Vec::new(),
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    fn run_terminal_command_async(&mut self, ctx: egui::Context) {
        let cmd = self.terminal_input.trim().to_string();
        if cmd.is_empty() || self.terminal_running {
            return;
        }
        self.terminal_input.clear();
        self.execute_shell_command_async(cmd, ctx);
    }

    fn execute_shell_command_async(&mut self, cmd: String, ctx: egui::Context) {
        if cmd.trim().is_empty() || self.terminal_running {
            return;
        }
        self.terminal_running = true;
        self.terminal_output.push_str(&format!("\n$ {cmd}\n"));

        let tx = self.tx.clone();
        let root = self.root.clone();
        self.rt.spawn(async move {
            let (shell, args) = platform::shell_command(&cmd);
            let mut command = Command::new(&shell);
            command.args(&args).current_dir(&root);
            let outcome = tokio::time::timeout(Duration::from_secs(30), command.output()).await;
            match outcome {
                Ok(Ok(out)) => {
                    let _ = tx.send(UiMessage::TerminalDone {
                        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
                        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
                        exit_code: out.status.code().unwrap_or(-1),
                    });
                }
                Ok(Err(err)) => {
                    let _ = tx.send(UiMessage::TerminalDone {
                        stdout: String::new(),
                        stderr: format!("failed to run `{shell}`: {err}"),
                        exit_code: -1,
                    });
                }
                Err(_) => {
                    let _ = tx.send(UiMessage::TerminalDone {
                        stdout: String::new(),
                        stderr: "command timed out after 30s".to_string(),
                        exit_code: 124,
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    fn browse_workspace_async(&self, ctx: egui::Context) {
        let tx = self.tx.clone();
        let start = self.root.clone();
        self.rt.spawn(async move {
            if let Ok(Some(picked)) = platform::pick_directory_dialog(&start).await {
                let _ = tx.send(UiMessage::PickedDirectory(picked));
                ctx.request_repaint();
            }
        });
    }

    fn create_workspace_entry(&mut self, target: CreateTarget, rel_path: &str, ctx: &egui::Context) {
        let trimmed = rel_path.trim();
        if trimmed.is_empty() {
            return;
        }
        let full = match resolve_safe_path(&self.root, trimmed) {
            Ok(p) => p,
            Err(err) => {
                self.status_banner = format!("Invalid path: {err}");
                return;
            }
        };

        match target {
            CreateTarget::Folder => {
                if let Err(err) = fs::create_dir_all(&full) {
                    self.status_banner = format!("Create folder failed: {err}");
                    return;
                }
                self.reindex_workspace(ctx);
                self.status_banner = format!("Created folder {trimmed}");
            }
            CreateTarget::File => {
                if let Some(parent) = full.parent() {
                    if let Err(err) = fs::create_dir_all(parent) {
                        self.status_banner = format!("Create parent folder failed: {err}");
                        return;
                    }
                }
                if !full.exists() {
                    if let Err(err) = fs::write(&full, "") {
                        self.status_banner = format!("Create file failed: {err}");
                        return;
                    }
                }
                self.reindex_workspace(ctx);
                self.open_file(&trimmed.replace('\\', "/"));
                self.status_banner = format!("Created {trimmed}");
            }
        }
    }

    fn run_active_file(&mut self, ctx: &egui::Context) {
        let Some(idx) = self.active_tab else {
            return;
        };
        let Some(tab) = self.tabs.get(idx) else {
            return;
        };
        let path = tab.path.clone();
        if tab.is_dirty() {
            self.save_active_tab(ctx);
        }
        match platform::run_command_for_file(&path, &self.root) {
            Some(cmd) => {
                self.show_terminal = true;
                self.status_banner = format!("Running {path}...");
                self.execute_shell_command_async(cmd, ctx.clone());
            }
            None => {
                self.show_terminal = true;
                self.status_banner = format!("No default runner for {path} — run manually in Terminal");
            }
        }
    }

    fn start_agent_turn(&mut self, prompt: String, ctx: egui::Context) {
        if prompt.trim().is_empty() || self.agent_running {
            return;
        }
        self.persist_config();

        let provider_cfg = match resolve_provider_config(
            &self.config.provider,
            Some(&self.config.base_url),
            Some(&self.api_key),
        ) {
            Ok(c) => c,
            Err(err) => {
                self.composer_log.push(ComposerEntry::Error(err));
                return;
            }
        };
        let router = match LlmRouter::new(provider_cfg) {
            Ok(r) => r,
            Err(err) => {
                self.composer_log
                    .push(ComposerEntry::Error(err.to_string()));
                return;
            }
        };
        let Some(index_snapshot) = self.index.clone() else {
            self.composer_log
                .push(ComposerEntry::Error("Workspace index is unavailable.".into()));
            return;
        };

        self.agent_running = true;
        self.agent_status = "starting...".to_string();
        self.composer_log.push(ComposerEntry::User(prompt.clone()));

        let mut cfg = AgentRunConfig::new(self.config.model.clone());
        cfg.auto_apply_edits = self.auto_apply;
        cfg.allow_check_commands = self.config.allow_check_commands;
        cfg.pinned_files = self.pinned_files.iter().cloned().collect();
        if let Some(tab) = self.active_tab.and_then(|i| self.tabs.get(i)) {
            cfg.active_context = Some(ActiveFileContext {
                path: tab.path.clone(),
                selected_text: None,
                start_line: None,
                end_line: None,
            });
        }

        let tx_ui = self.tx.clone();
        let root = self.root.clone();
        let context_snapshot = self.context.clone();
        let auto_apply = self.auto_apply;

        self.rt.spawn(async move {
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AgentEvent>();
            let tx_forward = tx_ui.clone();
            let ctx_forward = ctx.clone();

            let forwarder = tokio::spawn(async move {
                while let Some(ev) = ev_rx.recv().await {
                    let _ = tx_forward.send(UiMessage::Agent(ev));
                    ctx_forward.request_repaint();
                }
            });

            let result = run_react_turn_with_events(
                &router,
                &root,
                &index_snapshot,
                &context_snapshot,
                &prompt,
                &cfg,
                Some(ev_tx),
            )
            .await;

            let _ = forwarder.await;

            match result {
                Ok(res) => {
                    let _ = tx_ui.send(UiMessage::AgentFinished {
                        auto_applied: auto_apply && !res.proposed_diffs.is_empty(),
                    });
                }
                Err(err) => {
                    let _ = tx_ui.send(UiMessage::Agent(AgentEvent::Error {
                        message: err.to_string(),
                    }));
                    let _ = tx_ui.send(UiMessage::AgentFinished {
                        auto_applied: false,
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    fn drain_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                UiMessage::Agent(ev) => match ev {
                    AgentEvent::Status { message } => {
                        self.agent_status = message;
                    }
                    AgentEvent::Token { delta } => {
                        if let Some(ComposerEntry::AssistantStream(buf)) =
                            self.composer_log.last_mut()
                        {
                            buf.push_str(&delta);
                        } else {
                            self.composer_log
                                .push(ComposerEntry::AssistantStream(delta));
                        }
                    }
                    AgentEvent::ToolCall { call } => {
                        self.composer_log.push(ComposerEntry::ToolCall(format!(
                            "Tool: {}({})",
                            call.name, call.args
                        )));
                    }
                    AgentEvent::ToolObservation { tool, output } => {
                        let clipped: String = output.chars().take(600).collect();
                        self.composer_log
                            .push(ComposerEntry::ToolObservation(format!("[{tool}] {clipped}")));
                    }
                    AgentEvent::ProposedEdit { edit } => {
                        let decision = if edit.applied {
                            DiffDecision::Applied
                        } else {
                            DiffDecision::Pending
                        };
                        self.composer_log.push(ComposerEntry::Diff { edit, decision });
                    }
                    AgentEvent::FinalAnswer { content } => {
                        if !matches!(self.composer_log.last(), Some(ComposerEntry::AssistantStream(_)))
                        {
                            self.composer_log
                                .push(ComposerEntry::AssistantStream(content));
                        }
                    }
                    AgentEvent::Error { message } => {
                        self.composer_log.push(ComposerEntry::Error(message));
                    }
                },
                UiMessage::AgentFinished { auto_applied } => {
                    self.agent_running = false;
                    self.agent_status = "idle".to_string();
                    if auto_applied {
                        self.reindex_workspace(ctx);
                    }
                }
                UiMessage::OllamaModels { reachable, models } => {
                    self.ollama_reachable = Some(reachable);
                    self.ollama_models = models;
                }
                UiMessage::GitStatus {
                    is_repo,
                    branch,
                    changed,
                } => {
                    self.git_is_repo = is_repo;
                    self.git_branch = branch;
                    self.git_changed = changed;
                }
                UiMessage::PickedDirectory(path) => {
                    self.switch_workspace(path, ctx);
                }
                UiMessage::TerminalDone {
                    stdout,
                    stderr,
                    exit_code,
                } => {
                    self.terminal_running = false;
                    if !stdout.is_empty() {
                        self.terminal_output.push_str(&stdout);
                    }
                    if !stderr.is_empty() {
                        self.terminal_output.push_str(&stderr);
                    }
                    self.terminal_output
                        .push_str(&format!("[exit {exit_code}]\n"));
                }
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let save_pressed = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::S));
        let inline_pressed = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::I));
        let new_file_pressed = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::N));
        let term_pressed = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Backtick));
        let run_pressed = ctx.input(|i| i.key_pressed(egui::Key::F5));

        if save_pressed {
            self.save_active_tab(ctx);
        }
        if inline_pressed && self.active_tab.is_some() {
            self.show_inline_bar = !self.show_inline_bar;
        }
        if new_file_pressed {
            self.sidebar_tab = SidebarTab::Files;
            self.create_target = Some(CreateTarget::File);
        }
        if term_pressed {
            self.show_terminal = !self.show_terminal;
        }
        if run_pressed && self.active_tab.is_some() {
            self.run_active_file(ctx);
        }
    }
}

impl eframe::App for GoDeepApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_messages(ctx);
        self.handle_shortcuts(ctx);

        // Top command bar
        egui::TopBottomPanel::top("top_bar")
            .frame(egui::Frame::default().fill(BG_PANEL).inner_margin(8))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("GoDeep").strong().size(15.0).color(Color32::WHITE));
                    ui.separator();

                    let root_resp = ui.add(
                        egui::TextEdit::singleline(&mut self.root_input)
                            .desired_width(240.0)
                            .hint_text("Workspace directory..."),
                    );
                    if ui.button("Open").clicked()
                        || (root_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        let p = PathBuf::from(self.root_input.trim());
                        self.switch_workspace(p, ctx);
                    }

                    if ui
                        .button("Browse...")
                        .on_hover_text("Open folder using native OS directory picker")
                        .clicked()
                    {
                        self.browse_workspace_async(ctx.clone());
                    }

                    if ui.button("Reindex").clicked() {
                        self.reindex_workspace(ctx);
                    }

                    ui.separator();
                    let search_resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .desired_width(220.0)
                            .hint_text("Search code & symbols..."),
                    );
                    if ui.button("Search").clicked()
                        || (search_resp.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        self.run_search();
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let term_label = format!("Terminal ({}+`)", self.platform.primary_modifier);
                        if ui.selectable_label(self.show_terminal, term_label).clicked() {
                            self.show_terminal = !self.show_terminal;
                        }
                        if ui
                            .button(RichText::new("Karpathy Rules Active").color(GREEN).strong())
                            .clicked()
                        {
                            self.show_rules_modal = true;
                        }
                        if let Some(idx) = &self.index {
                            ui.label(
                                RichText::new(format!(
                                    "blake3:{}",
                                    &idx.root_hash().to_hex()[..10]
                                ))
                                .monospace()
                                .color(MUTED),
                            );
                        }
                    });
                });
            });

        // Bottom status bar
        egui::TopBottomPanel::bottom("status_bar")
            .frame(egui::Frame::default().fill(BG_PANEL).inner_margin(5))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&self.status_banner).monospace().size(11.5).color(MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let counts = self.index.as_ref().map_or_else(
                            || "no index".to_string(),
                            |i| format!("{} files · {} syms", i.file_count(), i.symbol_count()),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{}/{} · {} · {} skills · {}",
                                self.platform.os,
                                self.platform.arch,
                                self.platform.default_shell,
                                self.context.skills.len(),
                                counts
                            ))
                            .monospace()
                            .size(11.5)
                            .color(MUTED),
                        );
                    });
                });
            });

        // Left sidebar: Files | Git | Undo Checkpoints
        egui::SidePanel::left("left_sidebar")
            .default_width(260.0)
            .min_width(200.0)
            .frame(egui::Frame::default().fill(BG_PANEL).inner_margin(8))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.sidebar_tab, SidebarTab::Files, "Files");
                    let git_label = if self.git_is_repo {
                        format!("Git ({})", self.git_changed.len())
                    } else {
                        "Git".to_string()
                    };
                    if ui
                        .selectable_value(&mut self.sidebar_tab, SidebarTab::Git, git_label)
                        .clicked()
                    {
                        self.refresh_git_async(ctx.clone());
                    }
                    let cp_label = format!("Undo ({})", self.checkpoints.len());
                    ui.selectable_value(&mut self.sidebar_tab, SidebarTab::Checkpoints, cp_label);
                });
                ui.separator();

                match self.sidebar_tab {
                    SidebarTab::Files => {
                        ui.horizontal(|ui| {
                            if ui
                                .small_button(RichText::new("+ File").color(GREEN).strong())
                                .on_hover_text(format!("Create a new file ({}+N)", self.platform.primary_modifier))
                                .clicked()
                            {
                                self.create_target = Some(CreateTarget::File);
                            }
                            if ui
                                .small_button("+ Folder")
                                .on_hover_text("Create a new folder")
                                .clicked()
                            {
                                self.create_target = Some(CreateTarget::Folder);
                            }
                        });

                        if let Some(target) = self.create_target {
                            ui.add_space(4.0);
                            let hint = match target {
                                CreateTarget::File => "New file (e.g. main.py or src/app.rs)...",
                                CreateTarget::Folder => "New folder (e.g. src/utils)...",
                            };
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.create_path_input)
                                    .desired_width(f32::INFINITY)
                                    .hint_text(hint),
                            );
                            ui.horizontal(|ui| {
                                let enter = resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                if ui.small_button(RichText::new("Create").color(GREEN)).clicked()
                                    || enter
                                {
                                    let rel = std::mem::take(&mut self.create_path_input);
                                    self.create_target = None;
                                    self.create_workspace_entry(target, &rel, ctx);
                                }
                                if ui.small_button("Cancel").clicked() {
                                    self.create_path_input.clear();
                                    self.create_target = None;
                                }
                            });
                            ui.add_space(4.0);
                        }

                        ui.add(
                            egui::TextEdit::singleline(&mut self.file_filter)
                                .desired_width(f32::INFINITY)
                                .hint_text("Filter files..."),
                        );
                        ui.add_space(4.0);

                        let filter = self.file_filter.trim().to_ascii_lowercase();
                        let files: Vec<String> = self
                            .index
                            .as_ref()
                            .map(|idx| {
                                idx.list_files()
                                    .into_iter()
                                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                                    .filter(|p| {
                                        filter.is_empty()
                                            || p.to_ascii_lowercase().contains(&filter)
                                    })
                                    .take(400)
                                    .collect()
                            })
                            .unwrap_or_default();

                        let active_path = self
                            .active_tab
                            .and_then(|i| self.tabs.get(i))
                            .map(|t| t.path.clone());
                        let mut clicked_path = None;

                        egui::ScrollArea::vertical()
                            .id_salt("file_tree_scroll")
                            .max_height((ui.available_height() - 110.0).max(120.0))
                            .show(ui, |ui| {
                                for path in &files {
                                    let selected = active_path.as_deref() == Some(path.as_str());
                                    if ui
                                        .selectable_label(
                                            selected,
                                            RichText::new(path).monospace().size(12.0),
                                        )
                                        .clicked()
                                    {
                                        clicked_path = Some(path.clone());
                                    }
                                }
                            });

                        if let Some(p) = clicked_path {
                            self.open_file(&p);
                        }

                        ui.separator();
                        ui.label(RichText::new("LOADED SKILLS & RULES").size(10.5).color(MUTED));
                        ui.horizontal_wrapped(|ui| {
                            for rule in &self.context.rules {
                                if ui
                                    .small_button(RichText::new(&rule.name).color(GREEN).monospace())
                                    .clicked()
                                {
                                    self.show_rules_modal = true;
                                }
                            }
                            for skill in &self.context.skills {
                                ui.label(
                                    RichText::new(&skill.name)
                                        .monospace()
                                        .size(11.0)
                                        .color(ACCENT),
                                );
                            }
                        });
                    }

                    SidebarTab::Git => {
                        if !self.git_is_repo {
                            ui.label(RichText::new("Not a Git repository.").color(MUTED));
                        } else {
                            ui.label(
                                RichText::new(format!("Branch: {}", self.git_branch))
                                    .monospace()
                                    .strong()
                                    .color(ACCENT),
                            );
                            ui.add_space(4.0);
                            let mut open_git_path = None;
                            egui::ScrollArea::vertical()
                                .id_salt("git_changed_scroll")
                                .show(ui, |ui| {
                                    if self.git_changed.is_empty() {
                                        ui.label(RichText::new("Working tree clean.").color(GREEN));
                                    }
                                    for item in &self.git_changed {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(&item.status)
                                                    .monospace()
                                                    .strong()
                                                    .color(AMBER),
                                            );
                                            if ui
                                                .selectable_label(
                                                    false,
                                                    RichText::new(&item.path)
                                                        .monospace()
                                                        .size(12.0),
                                                )
                                                .clicked()
                                            {
                                                open_git_path = Some(item.path.clone());
                                            }
                                        });
                                    }
                                });
                            if let Some(p) = open_git_path {
                                self.open_file(&p);
                            }
                        }
                    }

                    SidebarTab::Checkpoints => {
                        let mut restore_id = None;
                        egui::ScrollArea::vertical()
                            .id_salt("checkpoints_scroll")
                            .show(ui, |ui| {
                                if self.checkpoints.is_empty() {
                                    ui.label(
                                        RichText::new(
                                            "No checkpoints yet. Saving or applying diffs snapshots prior file state automatically.",
                                        )
                                        .color(MUTED),
                                    );
                                }
                                for cp in &self.checkpoints {
                                    egui::Frame::group(ui.style())
                                        .fill(BG_CARD)
                                        .inner_margin(6)
                                        .show(ui, |ui| {
                                            ui.label(RichText::new(&cp.path).monospace().strong());
                                            ui.label(
                                                RichText::new(&cp.label).size(11.0).color(MUTED),
                                            );
                                            if ui
                                                .small_button(RichText::new("Restore").color(GREEN))
                                                .clicked()
                                            {
                                                restore_id = Some(cp.id.clone());
                                            }
                                        });
                                    ui.add_space(4.0);
                                }
                            });
                        if let Some(id) = restore_id {
                            let store = CheckpointStore::new(&self.root);
                            match store.restore(&id) {
                                Ok(rec) => {
                                    self.reload_tab_if_open(&rec.path);
                                    self.reindex_workspace(ctx);
                                    self.status_banner = format!("Restored {}", rec.path);
                                }
                                Err(err) => {
                                    self.status_banner = format!("Restore failed: {err}");
                                }
                            }
                        }
                    }
                }
            });

        // Right panel: Live Streaming AI Agent Composer
        egui::SidePanel::right("agent_panel")
            .default_width(400.0)
            .min_width(300.0)
            .frame(egui::Frame::default().fill(BG_PANEL).inner_margin(8))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("AGENT COMPOSER").strong().size(11.5).color(MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(&self.agent_status).monospace().color(ACCENT));
                    });
                });
                ui.separator();

                // Provider & Model controls
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("provider_select")
                        .selected_text(&self.config.provider)
                        .width(125.0)
                        .show_ui(ui, |ui| {
                            for p in ["ollama", "openai_compatible", "openai", "anthropic", "gemini"]
                            {
                                if ui
                                    .selectable_value(&mut self.config.provider, p.to_string(), p)
                                    .changed()
                                {
                                    self.persist_config();
                                }
                            }
                        });
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.config.model)
                                .desired_width(170.0)
                                .hint_text("Model name"),
                        )
                        .lost_focus()
                    {
                        self.persist_config();
                    }
                    if ui
                        .button("↻")
                        .on_hover_text("Detect local Ollama models")
                        .clicked()
                    {
                        self.detect_ollama_models_async(ctx.clone());
                    }
                });

                if self.config.provider == "ollama" {
                    ui.horizontal_wrapped(|ui| {
                        match self.ollama_reachable {
                            Some(true) if !self.ollama_models.is_empty() => {
                                ui.label(RichText::new("● Ollama:").size(11.0).color(GREEN));
                                let models = self.ollama_models.clone();
                                for m in models.iter().take(5) {
                                    if ui
                                        .small_button(RichText::new(m).monospace().size(11.0))
                                        .clicked()
                                    {
                                        self.config.model = m.clone();
                                        self.persist_config();
                                    }
                                }
                            }
                            Some(true) => {
                                ui.label(
                                    RichText::new("● Ollama online (no models pulled)")
                                        .size(11.0)
                                        .color(AMBER),
                                );
                            }
                            Some(false) => {
                                ui.label(
                                    RichText::new("○ Ollama offline (127.0.0.1:11434)")
                                        .size(11.0)
                                        .color(MUTED),
                                );
                            }
                            None => {}
                        }
                    });
                }

                ui.add(
                    egui::TextEdit::singleline(&mut self.config.base_url)
                        .desired_width(f32::INFINITY)
                        .hint_text("Optional base URL (e.g. http://127.0.0.1:11434)"),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.api_key)
                        .password(true)
                        .desired_width(f32::INFINITY)
                        .hint_text("Optional BYOK API key (in memory only)"),
                );

                // Pinned @file chips
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("+ Pin Active File").clicked() {
                        if let Some(tab) = self.active_tab.and_then(|i| self.tabs.get(i)) {
                            self.pinned_files.insert(tab.path.clone());
                        }
                    }
                    let mut remove_pin = None;
                    for p in &self.pinned_files {
                        if ui
                            .small_button(RichText::new(format!("@{p} ×")).color(ACCENT).monospace())
                            .clicked()
                        {
                            remove_pin = Some(p.clone());
                        }
                    }
                    if let Some(p) = remove_pin {
                        self.pinned_files.remove(&p);
                    }
                });

                ui.separator();

                // Composer message feed
                let mut pending_apply: Option<(usize, String, String)> = None;
                let mut pending_reject: Option<usize> = None;

                egui::ScrollArea::vertical()
                    .id_salt("agent_log_scroll")
                    .stick_to_bottom(true)
                    .max_height((ui.available_height() - 125.0).max(160.0))
                    .show(ui, |ui| {
                        for (idx, entry) in self.composer_log.iter().enumerate() {
                            match entry {
                                ComposerEntry::User(text) => {
                                    egui::Frame::group(ui.style())
                                        .fill(BG_CARD)
                                        .inner_margin(8)
                                        .show(ui, |ui| {
                                            ui.label(RichText::new("You").strong().color(ACCENT));
                                            ui.label(text);
                                        });
                                }
                                ComposerEntry::AssistantStream(text) => {
                                    egui::Frame::group(ui.style())
                                        .fill(BG_CANVAS)
                                        .inner_margin(8)
                                        .show(ui, |ui| {
                                            ui.label(text);
                                        });
                                }
                                ComposerEntry::ToolCall(text)
                                | ComposerEntry::ToolObservation(text) => {
                                    egui::Frame::group(ui.style())
                                        .fill(BG_CARD)
                                        .inner_margin(6)
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(text)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(MUTED),
                                            );
                                        });
                                }
                                ComposerEntry::Error(err) => {
                                    egui::Frame::group(ui.style())
                                        .fill(BG_CARD)
                                        .inner_margin(8)
                                        .show(ui, |ui| {
                                            ui.label(RichText::new(err).color(RED).monospace());
                                        });
                                }
                                ComposerEntry::Diff { edit, decision } => {
                                    egui::Frame::group(ui.style())
                                        .fill(BG_CANVAS)
                                        .inner_margin(8)
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{} (+{}/-{})",
                                                        edit.diff.path.display(),
                                                        edit.diff.insertions,
                                                        edit.diff.deletions
                                                    ))
                                                    .monospace()
                                                    .strong(),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| match decision {
                                                        DiffDecision::Applied => {
                                                            ui.label(
                                                                RichText::new("Applied")
                                                                    .color(GREEN)
                                                                    .strong(),
                                                            );
                                                        }
                                                        DiffDecision::Rejected => {
                                                            ui.label(
                                                                RichText::new("Rejected")
                                                                    .color(MUTED),
                                                            );
                                                        }
                                                        DiffDecision::Pending => {
                                                            if ui
                                                                .small_button(
                                                                    RichText::new("Reject")
                                                                        .color(RED),
                                                                )
                                                                .clicked()
                                                            {
                                                                pending_reject = Some(idx);
                                                            }
                                                            if ui
                                                                .small_button(
                                                                    RichText::new("Apply")
                                                                        .color(GREEN)
                                                                        .strong(),
                                                                )
                                                                .clicked()
                                                            {
                                                                pending_apply = Some((
                                                                    idx,
                                                                    edit.diff
                                                                        .path
                                                                        .to_string_lossy()
                                                                        .replace('\\', "/"),
                                                                    edit.proposed_content.clone(),
                                                                ));
                                                            }
                                                        }
                                                    },
                                                );
                                            });
                                            ui.separator();
                                            for line in edit.diff.unified.lines().take(30) {
                                                let color = if line.starts_with('+')
                                                    && !line.starts_with("+++")
                                                {
                                                    GREEN
                                                } else if line.starts_with('-')
                                                    && !line.starts_with("---")
                                                {
                                                    RED
                                                } else if line.starts_with("@@") {
                                                    ACCENT
                                                } else {
                                                    MUTED
                                                };
                                                ui.label(
                                                    RichText::new(line)
                                                        .monospace()
                                                        .size(11.0)
                                                        .color(color),
                                                );
                                            }
                                        });
                                }
                            }
                            ui.add_space(6.0);
                        }
                    });

                if let Some((idx, path, content)) = pending_apply {
                    if self
                        .write_file_with_checkpoint(
                            &path,
                            &content,
                            &format!("Agent Apply: {path}"),
                            ctx,
                        )
                        .is_ok()
                    {
                        if let Some(ComposerEntry::Diff { decision, .. }) =
                            self.composer_log.get_mut(idx)
                        {
                            *decision = DiffDecision::Applied;
                        }
                    }
                }
                if let Some(idx) = pending_reject {
                    if let Some(ComposerEntry::Diff { decision, .. }) =
                        self.composer_log.get_mut(idx)
                    {
                        *decision = DiffDecision::Rejected;
                    }
                }

                ui.separator();
                ui.add(
                    egui::TextEdit::multiline(&mut self.agent_prompt)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .hint_text("Ask GoDeep Agent..."),
                );
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.auto_apply, "Auto-apply");
                    if ui
                        .checkbox(&mut self.config.allow_check_commands, "Self-verify")
                        .on_hover_text(
                            "Allow agent to run safe allowlisted cargo/npm/pytest/go checks",
                        )
                        .changed()
                    {
                        self.persist_config();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let send_enabled = !self.agent_running && !self.agent_prompt.trim().is_empty();
                        if ui
                            .add_enabled(send_enabled, egui::Button::new("Run Agent"))
                            .clicked()
                        {
                            let prompt = std::mem::take(&mut self.agent_prompt);
                            self.start_agent_turn(prompt, ctx.clone());
                        }
                    });
                });
            });

        // Bottom drawer: Search results or Integrated Terminal
        if self.show_terminal {
            egui::TopBottomPanel::bottom("terminal_drawer")
                .resizable(true)
                .default_height(200.0)
                .frame(egui::Frame::default().fill(BG_CANVAS).inner_margin(8))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "TERMINAL ({})",
                                self.platform.default_shell
                            ))
                            .strong()
                            .size(11.0)
                            .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Hide").clicked() {
                                self.show_terminal = false;
                            }
                            if ui.small_button("Clear").clicked() {
                                self.terminal_output.clear();
                            }
                        });
                    });
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .id_salt("terminal_out_scroll")
                        .stick_to_bottom(true)
                        .max_height((ui.available_height() - 34.0).max(60.0))
                        .show(ui, |ui| {
                            ui.label(RichText::new(&self.terminal_output).monospace().size(12.0));
                        });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("$").monospace().color(ACCENT));
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.terminal_input)
                                .desired_width(ui.available_width() - 60.0)
                                .hint_text("Run shell command (e.g. git status, cargo test)..."),
                        );
                        if ui
                            .add_enabled(!self.terminal_running, egui::Button::new("Run"))
                            .clicked()
                            || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        {
                            self.run_terminal_command_async(ctx.clone());
                        }
                    });
                });
        }

        if self.show_search_drawer {
            egui::TopBottomPanel::bottom("search_drawer")
                .resizable(true)
                .default_height(170.0)
                .frame(egui::Frame::default().fill(BG_PANEL).inner_margin(8))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "SEARCH RESULTS ({} symbols, {} hits)",
                                self.search_symbols.len(),
                                self.search_hits.len()
                            ))
                            .strong()
                            .size(11.0)
                            .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Close").clicked() {
                                self.show_search_drawer = false;
                            }
                        });
                    });
                    ui.separator();
                    let mut open_hit_path = None;
                    egui::ScrollArea::vertical()
                        .id_salt("search_results_scroll")
                        .show(ui, |ui| {
                            for sym in &self.search_symbols {
                                let label = format!(
                                    "[sym:{:?}] {} — {}:{}",
                                    sym.kind,
                                    sym.symbol_name,
                                    sym.path.display(),
                                    sym.start_line
                                );
                                if ui
                                    .selectable_label(
                                        false,
                                        RichText::new(label).monospace().size(11.5).color(ACCENT),
                                    )
                                    .clicked()
                                {
                                    open_hit_path =
                                        Some(sym.path.to_string_lossy().replace('\\', "/"));
                                }
                            }
                            for hit in &self.search_hits {
                                let label = format!(
                                    "{}:{}  {}",
                                    hit.path.display(),
                                    hit.line,
                                    hit.preview
                                );
                                if ui
                                    .selectable_label(
                                        false,
                                        RichText::new(label).monospace().size(11.5),
                                    )
                                    .clicked()
                                {
                                    open_hit_path =
                                        Some(hit.path.to_string_lossy().replace('\\', "/"));
                                }
                            }
                        });
                    if let Some(p) = open_hit_path {
                        self.open_file(&p);
                    }
                });
        }

        // Center multi-tab code editor
        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(BG_CANVAS).inner_margin(8))
            .show(ctx, |ui| {
                // Tab bar
                let mut switch_to = None;
                let mut close_idx = None;
                ui.horizontal_wrapped(|ui| {
                    for (i, tab) in self.tabs.iter().enumerate() {
                        let selected = self.active_tab == Some(i);
                        let file_name = Path::new(&tab.path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(&tab.path);
                        let label = if tab.is_dirty() {
                            format!("{file_name} •")
                        } else {
                            file_name.to_string()
                        };
                        if ui
                            .selectable_label(selected, RichText::new(label).monospace())
                            .clicked()
                        {
                            switch_to = Some(i);
                        }
                        if ui.small_button("×").clicked() {
                            close_idx = Some(i);
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let has_tab = self.active_tab.is_some();
                        let save_lbl = format!("Save ({}+S)", self.platform.primary_modifier);
                        if ui
                            .add_enabled(has_tab, egui::Button::new(save_lbl))
                            .clicked()
                        {
                            self.save_active_tab(ctx);
                        }
                        let inline_lbl =
                            format!("Inline Edit ({}+I)", self.platform.primary_modifier);
                        if ui
                            .add_enabled(has_tab, egui::Button::new(inline_lbl))
                            .clicked()
                        {
                            self.show_inline_bar = !self.show_inline_bar;
                        }
                        if ui
                            .add_enabled(
                                has_tab && !self.terminal_running,
                                egui::Button::new(RichText::new("▶ Run (F5)").color(GREEN).strong()),
                            )
                            .on_hover_text("Save & run active file in the integrated terminal")
                            .clicked()
                        {
                            self.run_active_file(ctx);
                        }
                    });
                });

                if let Some(i) = switch_to {
                    self.active_tab = Some(i);
                }
                if let Some(i) = close_idx {
                    self.tabs.remove(i);
                    self.active_tab = if self.tabs.is_empty() {
                        None
                    } else {
                        Some(i.min(self.tabs.len() - 1))
                    };
                    self.persist_config();
                }

                // Inline Edit Bar (Cmd/Ctrl+I)
                if self.show_inline_bar {
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style())
                        .fill(BG_CARD)
                        .inner_margin(6)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Inline Edit:").color(ACCENT).strong());
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.inline_prompt)
                                        .desired_width(ui.available_width() - 150.0)
                                        .hint_text("Describe change for the active file..."),
                                );
                                if ui.button("Propose Diff").clicked()
                                    || (resp.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                                {
                                    let text = std::mem::take(&mut self.inline_prompt);
                                    self.show_inline_bar = false;
                                    self.start_agent_turn(
                                        format!(
                                            "Inline edit request for active file: {text}. Use propose_edit to output the updated file."
                                        ),
                                        ctx.clone(),
                                    );
                                }
                                if ui.button("Cancel").clicked() {
                                    self.show_inline_bar = false;
                                }
                            });
                        });
                }

                ui.separator();

                if let Some(idx) = self.active_tab {
                    if let Some(tab) = self.tabs.get_mut(idx) {
                        let ext = Path::new(&tab.path)
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or_default()
                            .to_string();
                        let mut layouter =
                            move |ui: &egui::Ui, text: &str, wrap_width: f32| {
                                let mut job = crate::syntax::highlight_to_layout_job(text, &ext);
                                job.wrap.max_width = wrap_width;
                                ui.fonts(|f| f.layout_job(job))
                            };

                        let min_rows = ((ui.available_height() / 18.0) as usize).max(20);
                        egui::ScrollArea::both()
                            .id_salt("code_editor_scroll")
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut tab.content)
                                        .code_editor()
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(min_rows)
                                        .layouter(&mut layouter),
                                );
                            });
                    }
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new(
                                "Select a file from the left tree to edit, or ask GoDeep Agent on the right.",
                            )
                            .color(MUTED),
                        );
                    });
                }
            });

        // Modal window inspecting inbuilt Karpathy rules + workspace rules
        if self.show_rules_modal {
            egui::Window::new("Active Engineering Rules (Inbuilt Karpathy Discipline)")
                .open(&mut self.show_rules_modal)
                .default_width(600.0)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("rules_modal_scroll")
                        .max_height(460.0)
                        .show(ui, |ui| {
                            for rule in &self.context.rules {
                                let badge = if rule.is_builtin() {
                                    "Inbuilt GoDeep Rule"
                                } else {
                                    "Workspace Rule"
                                };
                                ui.label(
                                    RichText::new(format!("{} ({badge})", rule.name))
                                        .strong()
                                        .color(GREEN),
                                );
                                ui.label(RichText::new(&rule.content).monospace().size(12.0));
                                ui.separator();
                            }
                        });
                });
        }
    }
}

fn apply_obsidian_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_PANEL;
    visuals.window_fill = BG_PANEL;
    visuals.extreme_bg_color = BG_CANVAS;
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(56, 189, 248, 60);
    visuals.hyperlink_color = ACCENT;
    ctx.set_visuals(visuals);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_tab_tracks_dirty_state() {
        let mut tab = EditorTab {
            path: "src/main.rs".into(),
            content: "fn main() {}".into(),
            saved_content: "fn main() {}".into(),
        };
        assert!(!tab.is_dirty());
        tab.content.push_str("\n// edit");
        assert!(tab.is_dirty());
    }
}
