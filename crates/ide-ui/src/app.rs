//! Native GPU-accelerated GoDeep desktop IDE built with `eframe` / `egui`.
//!
//! All indexing, diffing, LLM streaming, Karpathy rules, checkpoints, and ReAct
//! execution remain inside the headless workspace crates; this module renders
//! state at 60 FPS and dispatches async work to a background Tokio runtime.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use eframe::egui::{self, Color32, RichText};
use godeep_agent_core::{
    probe_public_api, resolve_safe_path, run_react_turn_with_events, ActiveFileContext, AgentEvent,
    AgentRunConfig, ApiProbeResult, CheckpointRecord, CheckpointStore, ProposedEdit,
    PublicApisCatalog, WorkspaceContext,
};
use godeep_comms_suite::{
    format_inbox_item_for_agent, triage_priority, ChannelId, DormantCommsRuntime, InboxCategory,
    InboxPriority, MatrixRestClient, WorkInboxItem, WorkInboxStore,
};
use godeep_editor_core::{
    compute_unified_diff, has_conflict_markers, parse_conflict_markers, resolve_all_conflicts,
    resolve_conflict, MergeChoice,
};
use godeep_index_core::{CodebaseIndexer, SearchHit, SymbolChunk, WorkspaceIndex};
use godeep_llm_router::{
    detect_provider_from_api_key, discover_local_ollama_models_on_disk, LlmRouter,
};
use godeep_lsp_client::{
    format_diagnostics_for_agent, Diagnostic, DiagnosticSeverity, LspEvent, LspManager,
};
use godeep_mcp_host::{McpRegistry, McpServerState, McpStatusSnapshot};
use godeep_org_pack::{
    build_oidc_login_request, OrgPackError, OrgPackState, STARTER_ORG_PACK_TOML,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};

use crate::config::{resolve_provider_config, WorkspaceConfig};
use crate::dap::{default_dap_adapter_for_file, DapClient, DapEvent, StackFrameInfo};
use crate::icons::{
    activity_rail_button, ai_spark_toggle_button, command_palette_bar_button, paint_chevron,
    paint_file_glyph, paint_folder_glyph, paint_git_branch_glyph, toolbar_icon_button,
    welcome_action_button, workspace_switcher_button, ActivityIcon, ToolbarIcon, WelcomeIcon,
};
use crate::marketplace::{
    builtin_catalog, install_agent_skill, install_mcp_server, is_binary_on_path,
    is_mcp_server_installed, is_skill_installed, uninstall_agent_skill, uninstall_mcp_server,
    ExtensionPayload, MarketplaceFilter,
};
use crate::platform::{self, PlatformInfo};
use crate::theme::{apply_theme, configure_fonts, semibold_font, ThemeId, ThemePalette};

const ACCENT: Color32 = Color32::from_rgb(96, 165, 250);
const GREEN: Color32 = Color32::from_rgb(74, 222, 128);
const AMBER: Color32 = Color32::from_rgb(251, 191, 36);
const RED: Color32 = Color32::from_rgb(248, 113, 113);
const MUTED: Color32 = Color32::from_rgb(142, 142, 147);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Files,
    Search,
    Git,
    Checkpoints,
    Marketplace,
}

#[derive(Clone, Default)]
struct EditorLayoutCache {
    content_len: usize,
    content_hash: u64,
    is_dark: bool,
    ppp_bits: u32,
    galley: Option<Arc<egui::Galley>>,
}

impl EditorLayoutCache {
    fn get(
        &self,
        len: usize,
        hash: u64,
        is_dark: bool,
        ppp_bits: u32,
    ) -> Option<Arc<egui::Galley>> {
        if self.content_len == len
            && self.content_hash == hash
            && self.is_dark == is_dark
            && self.ppp_bits == ppp_bits
        {
            self.galley.as_ref().map(Arc::clone)
        } else {
            None
        }
    }

    fn store(
        &mut self,
        len: usize,
        hash: u64,
        is_dark: bool,
        ppp_bits: u32,
        galley: Arc<egui::Galley>,
    ) {
        self.content_len = len;
        self.content_hash = hash;
        self.is_dark = is_dark;
        self.ppp_bits = ppp_bits;
        self.galley = Some(galley);
    }

    fn invalidate(&mut self) {
        self.galley = None;
    }
}

#[derive(Clone, Default)]
struct EditorGutterCache {
    content_len: usize,
    content_hash: u64,
    line_count: usize,
    gutter_text: String,
}

impl EditorGutterCache {
    fn ensure(&mut self, text: &str, hash: u64) -> (usize, &str) {
        if self.content_len != text.len()
            || self.content_hash != hash
            || self.gutter_text.is_empty()
        {
            let line_count = text.lines().count().max(1) + usize::from(text.ends_with('\n'));
            self.content_len = text.len();
            self.content_hash = hash;
            self.line_count = line_count;
            self.gutter_text = format_line_numbers(line_count);
        }
        (self.line_count, &self.gutter_text)
    }
}

#[derive(Clone)]
struct EditorTab {
    path: String,
    content: String,
    saved_content: String,
    layout_cache: EditorLayoutCache,
    gutter_cache: EditorGutterCache,
}

impl EditorTab {
    fn new(path: String, content: String) -> Self {
        Self {
            path,
            saved_content: content.clone(),
            content,
            layout_cache: EditorLayoutCache::default(),
            gutter_cache: EditorGutterCache::default(),
        }
    }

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
    ProviderModels {
        provider: String,
        result: Result<Vec<String>, String>,
        offline_local_models: Vec<String>,
    },
    GitStatus {
        is_repo: bool,
        branch: String,
        changed: Vec<GitChangedFile>,
    },
    PickedDirectory(PathBuf),
    TerminalChunk(String),
    TerminalDone {
        exit_code: i32,
    },
    Lsp(LspEvent),
    McpStatus(McpStatusSnapshot),
    DapStarted(Arc<DapClient>),
    Dap(DapEvent),
    PublicApisSynced(Result<PublicApisCatalog, String>),
    PublicApiProbed(Result<ApiProbeResult, String>),
}

const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/icons/godeep-icon-256.png");

/// Launch the native GPU-accelerated GoDeep desktop application.
pub fn run_desktop(initial_workspace: PathBuf) -> Result<(), String> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([960.0, 620.0])
        .with_title("GoDeep");
    if let Ok(icon) = eframe::icon_data::from_png_bytes(APP_ICON_PNG) {
        viewport = viewport.with_icon(Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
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
    theme: ThemeId,
    palette: ThemePalette,
    logo_texture: Option<egui::TextureHandle>,
    root: PathBuf,
    root_input: String,
    index: Option<WorkspaceIndex>,
    context: WorkspaceContext,
    config: WorkspaceConfig,
    status_banner: String,

    // Layout & Sidebar
    show_sidebar: bool,
    show_agent_panel: bool,
    sidebar_tab: SidebarTab,
    file_filter: String,
    cached_indexed_files: Vec<String>,
    cached_file_tree: FileTreeNode,
    expanded_dirs: BTreeSet<String>,
    selected_dir: Option<String>,
    create_target: Option<CreateTarget>,
    create_path_input: String,
    create_input_focus: bool,
    rename_source: Option<String>,
    rename_input: String,
    delete_confirm_path: Option<String>,
    git_is_repo: bool,
    git_branch: String,
    git_changed: Vec<GitChangedFile>,
    checkpoints: Vec<CheckpointRecord>,
    show_rules_modal: bool,
    show_settings_modal: bool,

    // Quick Open (Cmd/Ctrl+P) & Command Palette (Cmd/Ctrl+Shift+P)
    show_quick_open: bool,
    quick_open_query: String,
    quick_open_selected: usize,
    quick_open_focus: bool,
    show_command_palette: bool,
    command_palette_query: String,
    command_palette_focus: bool,

    // Multi-tab editor, Split pane (v1.0), Find/Replace (Cmd/Ctrl+F) & inline edit
    tabs: Vec<EditorTab>,
    active_tab: Option<usize>,
    split_tab: Option<usize>,
    show_outline: bool,
    show_find_bar: bool,
    find_query: String,
    replace_query: String,
    find_focus: bool,
    show_inline_bar: bool,
    inline_prompt: String,

    // Native Extensions Marketplace (v0.9) & Opt-in Public APIs Hub plugin
    marketplace_query: String,
    marketplace_filter: MarketplaceFilter,
    public_apis_catalog: Option<PublicApisCatalog>,
    public_apis_syncing: bool,
    public_apis_status: String,
    public_apis_query: String,
    public_apis_no_auth_only: bool,
    public_apis_probing: bool,
    public_apis_probe_output: Option<String>,

    // Search drawer
    search_query: String,
    show_search_drawer: bool,
    search_hits: Vec<SearchHit>,
    search_symbols: Vec<SymbolChunk>,

    // Integrated interactive terminal
    show_terminal: bool,
    terminal_height: f32,
    terminal_input: String,
    terminal_output: String,
    terminal_running: bool,
    terminal_stdin_tx: Option<mpsc::UnboundedSender<String>>,
    terminal_kill_tx: Option<oneshot::Sender<()>>,

    // LSP diagnostics & Problems drawer (v0.2)
    lsp: Arc<LspManager>,
    lsp_doc_versions: HashMap<String, i32>,
    lsp_diagnostics: HashMap<PathBuf, Vec<Diagnostic>>,
    lsp_servers_ready: Vec<String>,
    show_problems: bool,

    // MCP Host (.mcp.json) servers & tools (v0.3)
    mcp_registry: Arc<McpRegistry>,
    mcp_status: McpStatusSnapshot,
    show_mcp_modal: bool,

    // 3-Way Git Merge & DAP Debugger (v0.4)
    show_merge_modal: bool,
    show_debug_drawer: bool,
    dap_client: Option<Arc<DapClient>>,
    dap_program_input: String,
    dap_breakpoints: Vec<(String, usize)>,
    dap_bp_line_input: String,
    dap_stopped_thread: Option<i64>,
    dap_frames: Vec<StackFrameInfo>,
    dap_log: String,

    // Organization Pack & Seat Licensing (v0.5)
    org_pack: OrgPackState,
    show_org_modal: bool,
    oidc_preview_url: Option<String>,

    // Dormant Team Chat & Live Huddles (v0.6)
    comms: DormantCommsRuntime,
    show_team_modal: bool,
    active_channel: String,
    team_message_input: String,
    huddle_room_input: String,

    // Actionable Work Inbox (v0.7)
    work_inbox: WorkInboxStore,
    show_inbox_modal: bool,
    inbox_new_subject: String,
    inbox_new_details: String,

    // Agent Composer
    api_key: String,
    last_fetched_key: String,
    editing_api_key: bool,
    show_composer_settings: bool,
    show_skills_drawer: bool,
    auto_apply: bool,
    available_models: Vec<String>,
    models_status: String,
    models_loading: bool,
    last_ollama_model: Option<(String, String)>,
    pinned_files: BTreeSet<String>,
    agent_prompt: String,
    agent_running: bool,
    agent_status: String,
    composer_log: Vec<ComposerEntry>,
}

impl GoDeepApp {
    fn new(cc: &eframe::CreationContext<'_>, root: PathBuf) -> Self {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to start Tokio runtime"),
        );
        let (tx, rx) = mpsc::unbounded_channel();

        let platform = platform::detect_platform();
        let config = WorkspaceConfig::load(&root);
        let theme = ThemeId::from_id(&config.theme);
        configure_fonts(&cc.egui_ctx);
        let palette = apply_theme(&cc.egui_ctx, theme);
        let logo_texture = eframe::icon_data::from_png_bytes(APP_ICON_PNG).ok().map(|icon| {
            let color_image = egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            );
            cc.egui_ctx.load_texture(
                "godeep_logo",
                color_image,
                egui::TextureOptions::LINEAR,
            )
        });
        let index = WorkspaceIndex::build(&root).ok();
        let (cached_indexed_files, cached_file_tree) = build_cached_explorer_data(index.as_ref());
        let context = WorkspaceContext::load(&root).unwrap_or_else(|_| WorkspaceContext {
            root: root.clone(),
            rules: vec![godeep_agent_core::RuleDoc::builtin_karpathy()],
            agents_md: None,
            playbook: None,
            skills: Vec::new(),
        });
        let checkpoints = CheckpointStore::new(&root).list();
        let lsp = spawn_lsp_manager(&rt, &tx, cc.egui_ctx.clone(), root.clone());
        let mcp_registry = Arc::new(McpRegistry::from_workspace(&root));
        let mcp_status = mcp_registry.status_snapshot();
        let org_pack = OrgPackState::load(&root);
        let public_apis_catalog = if config.public_apis_enabled {
            Some(PublicApisCatalog::load_or_starter(&root))
        } else {
            None
        };
        let work_inbox = WorkInboxStore::load(&root);

        let mut app = Self {
            rt,
            tx,
            rx,
            platform,
            theme,
            palette,
            logo_texture,
            root_input: root.display().to_string(),
            root: root.clone(),
            index,
            context,
            config: config.clone(),
            status_banner: "Ready".to_string(),
            show_sidebar: true,
            show_agent_panel: true,
            sidebar_tab: SidebarTab::Files,
            file_filter: String::new(),
            cached_indexed_files,
            cached_file_tree,
            expanded_dirs: BTreeSet::new(),
            selected_dir: None,
            create_target: None,
            create_path_input: String::new(),
            create_input_focus: false,
            rename_source: None,
            rename_input: String::new(),
            delete_confirm_path: None,
            git_is_repo: false,
            git_branch: String::new(),
            git_changed: Vec::new(),
            checkpoints,
            show_rules_modal: false,
            show_settings_modal: false,
            show_quick_open: false,
            quick_open_query: String::new(),
            quick_open_selected: 0,
            quick_open_focus: false,
            show_command_palette: false,
            command_palette_query: String::new(),
            command_palette_focus: false,
            tabs: Vec::new(),
            active_tab: None,
            split_tab: None,
            show_outline: true,
            show_find_bar: false,
            find_query: String::new(),
            replace_query: String::new(),
            find_focus: false,
            show_inline_bar: false,
            inline_prompt: String::new(),
            marketplace_query: String::new(),
            marketplace_filter: MarketplaceFilter::All,
            public_apis_catalog,
            public_apis_syncing: false,
            public_apis_status: String::new(),
            public_apis_query: String::new(),
            public_apis_no_auth_only: true,
            public_apis_probing: false,
            public_apis_probe_output: None,
            search_query: String::new(),
            show_search_drawer: false,
            search_hits: Vec::new(),
            search_symbols: Vec::new(),
            show_terminal: false,
            terminal_height: 220.0,
            terminal_input: String::new(),
            terminal_output:
                "Ready. Commands & interactive stdin run directly inside this IDE terminal.\n"
                    .to_string(),
            terminal_running: false,
            terminal_stdin_tx: None,
            terminal_kill_tx: None,
            lsp,
            lsp_doc_versions: HashMap::new(),
            lsp_diagnostics: HashMap::new(),
            lsp_servers_ready: Vec::new(),
            show_problems: false,
            mcp_registry,
            mcp_status,
            show_mcp_modal: false,
            show_merge_modal: false,
            show_debug_drawer: false,
            dap_client: None,
            dap_program_input: String::new(),
            dap_breakpoints: Vec::new(),
            dap_bp_line_input: "1".to_string(),
            dap_stopped_thread: None,
            dap_frames: Vec::new(),
            dap_log: "DAP ready. Add a breakpoint or click Start Debug on the active file.\n"
                .to_string(),
            org_pack,
            show_org_modal: false,
            oidc_preview_url: None,
            comms: DormantCommsRuntime::dormant(),
            show_team_modal: false,
            active_channel: "#engineering".to_string(),
            team_message_input: String::new(),
            huddle_room_input: "godeep-huddle".to_string(),
            work_inbox,
            show_inbox_modal: false,
            inbox_new_subject: String::new(),
            inbox_new_details: String::new(),
            api_key: String::new(),
            last_fetched_key: String::new(),
            editing_api_key: false,
            show_composer_settings: false,
            show_skills_drawer: false,
            auto_apply: false,
            available_models: Vec::new(),
            models_status: String::new(),
            models_loading: false,
            last_ollama_model: None,
            pinned_files: BTreeSet::new(),
            agent_prompt: String::new(),
            agent_running: false,
            agent_status: "idle".to_string(),
            composer_log: vec![ComposerEntry::AssistantStream(
                "Ready. Inbuilt Andrej Karpathy Coding Discipline is active on every turn. Ask to inspect code, search symbols, or propose 1-click unified diffs.".to_string(),
            )],
        };

        for path in config.open_tabs.iter().take(8) {
            app.open_file(path);
        }
        app.refresh_git_async(cc.egui_ctx.clone());
        app.fetch_provider_models_async(cc.egui_ctx.clone());
        app.connect_mcp_async(cc.egui_ctx.clone());
        app
    }

    fn persist_config(&mut self) {
        self.config.open_tabs = self.tabs.iter().map(|t| t.path.clone()).collect();
        self.config.theme = self.theme.id().to_string();
        let _ = self.config.save(&self.root);
    }

    fn set_theme(&mut self, theme: ThemeId, ctx: &egui::Context) {
        self.theme = theme;
        self.palette = apply_theme(ctx, theme);
        self.config.theme = theme.id().to_string();
        self.persist_config();
        self.status_banner = format!("Switched theme to {}", theme.label());
    }

    fn switch_workspace(&mut self, new_root: PathBuf, ctx: &egui::Context) {
        if !new_root.is_dir() {
            self.status_banner = format!("Directory not found: {}", new_root.display());
            return;
        }
        let prev_root_str = self.root.display().to_string();
        let mut recent = self.config.recent_workspaces.clone();
        if !prev_root_str.is_empty() && !recent.contains(&prev_root_str) {
            recent.insert(0, prev_root_str);
            recent.truncate(6);
        }
        self.root = new_root.clone();
        self.root_input = new_root.display().to_string();
        self.config = WorkspaceConfig::load(&new_root);
        for r in recent {
            if !self.config.recent_workspaces.contains(&r) {
                self.config.recent_workspaces.push(r);
            }
        }
        self.config.recent_workspaces.truncate(6);
        self.theme = ThemeId::from_id(&self.config.theme);
        self.palette = apply_theme(ctx, self.theme);
        self.expanded_dirs.clear();
        self.selected_dir = None;
        self.index = WorkspaceIndex::build(&new_root).ok();
        self.refresh_explorer_cache();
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
        self.split_tab = None;
        self.pinned_files.clear();
        self.lsp = spawn_lsp_manager(&self.rt, &self.tx, ctx.clone(), new_root.clone());
        self.lsp_doc_versions.clear();
        self.lsp_diagnostics.clear();
        self.lsp_servers_ready.clear();
        self.mcp_registry = Arc::new(McpRegistry::from_workspace(new_root.clone()));
        self.mcp_status = self.mcp_registry.status_snapshot();
        self.org_pack = OrgPackState::load(&new_root);
        self.work_inbox = WorkInboxStore::load(&new_root);
        self.public_apis_catalog = if self.config.public_apis_enabled {
            Some(PublicApisCatalog::load_or_starter(&new_root))
        } else {
            None
        };
        self.public_apis_probe_output = None;
        self.public_apis_status.clear();
        self.oidc_preview_url = None;
        let open_tabs = self.config.open_tabs.clone();
        for p in open_tabs.iter().take(8) {
            self.open_file(p);
        }
        self.refresh_git_async(ctx.clone());
        self.connect_mcp_async(ctx.clone());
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
                self.refresh_explorer_cache();
            }
            Err(err) => self.status_banner = format!("Index error: {err}"),
        }
        if let Ok(new_ctx) = WorkspaceContext::load(&self.root) {
            self.context = new_ctx;
        }
        self.checkpoints = CheckpointStore::new(&self.root).list();
        self.refresh_git_async(ctx.clone());
    }

    fn refresh_explorer_cache(&mut self) {
        let (files, tree) = build_cached_explorer_data(self.index.as_ref());
        self.cached_indexed_files = files;
        self.cached_file_tree = tree;
    }

    fn check_effective_provider(&self, provider: &str) -> Result<(), OrgPackError> {
        check_provider_policy(
            &self.org_pack,
            self.config.show_enterprise_features,
            provider,
        )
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
        let normalized = rel_path.replace('\\', "/");
        self.notify_lsp_open(&normalized, &content);
        self.tabs.push(EditorTab::new(normalized, content));
        self.active_tab = Some(self.tabs.len() - 1);
        self.persist_config();
    }

    fn notify_lsp_open(&mut self, rel_path: &str, content: &str) {
        let Ok(full) = resolve_safe_path(&self.root, rel_path) else {
            return;
        };
        let version = self
            .lsp_doc_versions
            .entry(rel_path.to_string())
            .and_modify(|v| *v += 1)
            .or_insert(1);
        let ver = *version;
        let lsp = Arc::clone(&self.lsp);
        let text = content.to_string();
        self.rt.spawn(async move {
            lsp.notify_open(&full, ver, &text).await;
        });
    }

    fn notify_lsp_save(&mut self, rel_path: &str, content: &str) {
        let Ok(full) = resolve_safe_path(&self.root, rel_path) else {
            return;
        };
        let version = self
            .lsp_doc_versions
            .entry(rel_path.to_string())
            .and_modify(|v| *v += 1)
            .or_insert(1);
        let ver = *version;
        let lsp = Arc::clone(&self.lsp);
        let text = content.to_string();
        self.rt.spawn(async move {
            lsp.notify_save(&full, ver, &text).await;
        });
    }

    fn all_lsp_diagnostics(&self) -> Vec<Diagnostic> {
        let mut all: Vec<Diagnostic> = self.lsp_diagnostics.values().flatten().cloned().collect();
        all.sort_by_key(|d| (d.path.clone(), d.line, d.column));
        all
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
        self.refresh_explorer_cache();
        self.checkpoints = CheckpointStore::new(&self.root).list();
        self.refresh_git_async(ctx.clone());
        self.reload_tab_if_open(rel_path);
        self.notify_lsp_save(&rel_path.replace('\\', "/"), content);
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
            let mut branch_cmd = Command::new("git");
            branch_cmd.args(["branch", "--show-current"]).current_dir(&root);
            configure_no_window(&mut branch_cmd);
            let branch_out = branch_cmd.output().await;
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
            let mut status_cmd = Command::new("git");
            status_cmd.args(["status", "--porcelain"]).current_dir(&root);
            configure_no_window(&mut status_cmd);
            if let Ok(out) = status_cmd.output().await {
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

    fn fetch_provider_models_async(&mut self, ctx: egui::Context) {
        let provider = self.config.provider.clone();
        let cfg = match resolve_provider_config(
            &provider,
            Some(&self.config.base_url),
            Some(&self.api_key),
        ) {
            Ok(c) => c,
            Err(err) => {
                self.available_models.clear();
                self.models_loading = false;
                self.models_status = err;
                return;
            }
        };
        let router = match LlmRouter::new(cfg) {
            Ok(r) => r,
            Err(err) => {
                self.available_models.clear();
                self.models_loading = false;
                self.models_status = err.to_string();
                return;
            }
        };

        self.models_loading = true;
        self.models_status = format!("Checking {provider} models...");
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let result = router.list_models().await.map_err(|e| e.to_string());
            let offline_local_models = if provider == "ollama" && result.is_err() {
                discover_local_ollama_models_on_disk()
            } else {
                Vec::new()
            };
            let _ = tx.send(UiMessage::ProviderModels {
                provider,
                result,
                offline_local_models,
            });
            ctx.request_repaint();
        });
    }

    fn submit_terminal_input(&mut self, ctx: egui::Context) {
        let text = std::mem::take(&mut self.terminal_input);
        if self.terminal_running {
            // Send interactive stdin line directly to the running child process.
            if let Some(tx) = &self.terminal_stdin_tx {
                let _ = tx.send(format!("{text}\n"));
                self.terminal_output.push_str(&format!("{text}\n"));
            }
            return;
        }
        let cmd = text.trim().to_string();
        if cmd.is_empty() {
            return;
        }
        self.execute_shell_command_async(cmd, ctx);
    }

    fn stop_terminal_process(&mut self) {
        if let Some(kill_tx) = self.terminal_kill_tx.take() {
            let _ = kill_tx.send(());
        }
        self.terminal_stdin_tx = None;
        self.terminal_output.push_str("\n[stopped by user]\n");
    }

    fn execute_shell_command_async(&mut self, cmd: String, ctx: egui::Context) {
        if cmd.trim().is_empty() || self.terminal_running {
            return;
        }
        self.terminal_running = true;
        self.terminal_output.push_str(&format!("\n$ {cmd}\n"));

        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
        let (kill_tx, mut kill_rx) = oneshot::channel::<()>();
        self.terminal_stdin_tx = Some(stdin_tx);
        self.terminal_kill_tx = Some(kill_tx);

        let tx = self.tx.clone();
        let root = self.root.clone();
        self.rt.spawn(async move {
            let (shell, args) = platform::shell_command(&cmd);
            let mut command = Command::new(&shell);
            command
                .args(&args)
                .current_dir(&root)
                .env("PYTHONUNBUFFERED", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            configure_no_window(&mut command);

            let mut child = match command.spawn() {
                Ok(c) => c,
                Err(err) => {
                    let _ = tx.send(UiMessage::TerminalChunk(format!(
                        "failed to run `{shell}`: {err}\n"
                    )));
                    let _ = tx.send(UiMessage::TerminalDone { exit_code: -1 });
                    ctx.request_repaint();
                    return;
                }
            };

            if let Some(mut child_stdin) = child.stdin.take() {
                tokio::spawn(async move {
                    while let Some(line) = stdin_rx.recv().await {
                        if child_stdin.write_all(line.as_bytes()).await.is_err() {
                            break;
                        }
                        let _ = child_stdin.flush().await;
                    }
                });
            }

            if let Some(mut stdout) = child.stdout.take() {
                let tx_out = tx.clone();
                let ctx_out = ctx.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = stdout.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let chunk = String::from_utf8_lossy(&buf[..n]).to_string();
                        let _ = tx_out.send(UiMessage::TerminalChunk(chunk));
                        ctx_out.request_repaint();
                    }
                });
            }

            if let Some(mut stderr) = child.stderr.take() {
                let tx_err = tx.clone();
                let ctx_err = ctx.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = stderr.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let chunk = String::from_utf8_lossy(&buf[..n]).to_string();
                        let _ = tx_err.send(UiMessage::TerminalChunk(chunk));
                        ctx_err.request_repaint();
                    }
                });
            }

            let exit_code = tokio::select! {
                status = child.wait() => {
                    status.ok().and_then(|s| s.code()).unwrap_or(-1)
                }
                _ = &mut kill_rx => {
                    let _ = child.kill().await;
                    -1
                }
            };

            let _ = tx.send(UiMessage::TerminalDone { exit_code });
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

    fn rename_workspace_file(&mut self, old_rel: &str, new_rel: &str, ctx: &egui::Context) {
        let old_norm = old_rel.trim().replace('\\', "/");
        let new_norm = new_rel.trim().replace('\\', "/");
        if old_norm.is_empty() || new_norm.is_empty() || old_norm == new_norm {
            return;
        }
        let old_full = match resolve_safe_path(&self.root, &old_norm) {
            Ok(p) => p,
            Err(err) => {
                self.status_banner = format!("Invalid source path: {err}");
                return;
            }
        };
        let new_full = match resolve_safe_path(&self.root, &new_norm) {
            Ok(p) => p,
            Err(err) => {
                self.status_banner = format!("Invalid target path: {err}");
                return;
            }
        };
        if new_full.exists() {
            self.status_banner = format!("Target already exists: {new_norm}");
            return;
        }
        if let Some(parent) = new_full.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                self.status_banner = format!("Create parent folder failed: {err}");
                return;
            }
        }
        if let Err(err) = fs::rename(&old_full, &new_full) {
            self.status_banner = format!("Rename failed: {err}");
            return;
        }
        for tab in &mut self.tabs {
            if tab.path == old_norm {
                tab.path = new_norm.clone();
                tab.layout_cache.invalidate();
            }
        }
        if self.pinned_files.remove(&old_norm) {
            self.pinned_files.insert(new_norm.clone());
        }
        self.persist_config();
        self.reindex_workspace(ctx);
        self.status_banner = format!("Renamed {old_norm} -> {new_norm}");
    }

    fn delete_workspace_file(&mut self, rel_path: &str, ctx: &egui::Context) {
        let norm = rel_path.trim().replace('\\', "/");
        if norm.is_empty() {
            return;
        }
        let full = match resolve_safe_path(&self.root, &norm) {
            Ok(p) => p,
            Err(err) => {
                self.status_banner = format!("Invalid path: {err}");
                return;
            }
        };
        if !full.is_file() {
            self.status_banner = format!("Not a file: {norm}");
            return;
        }
        let store = CheckpointStore::new(&self.root);
        let _ = store.capture_before_write(&norm, format!("Before delete: {norm}"));
        if let Err(err) = fs::remove_file(&full) {
            self.status_banner = format!("Delete failed: {err}");
            return;
        }
        if let Some(pos) = self.tabs.iter().position(|t| t.path == norm) {
            self.tabs.remove(pos);
            self.active_tab = if self.tabs.is_empty() {
                None
            } else {
                Some(pos.min(self.tabs.len() - 1))
            };
        }
        self.pinned_files.remove(&norm);
        self.persist_config();
        self.reindex_workspace(ctx);
        self.status_banner = format!("Deleted {norm} (recoverable from Undo tab)");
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
        if let Err(err) = self.check_effective_provider(&self.config.provider) {
            self.composer_log.push(ComposerEntry::Error(err.to_string()));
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
        if self.config.provider == "ollama" && !self.config.model.trim().is_empty() {
            let base = if self.config.base_url.trim().is_empty() {
                "http://127.0.0.1:11434".to_string()
            } else {
                self.config.base_url.trim().to_string()
            };
            self.last_ollama_model = Some((base, self.config.model.trim().to_string()));
        }
        self.composer_log.push(ComposerEntry::User(prompt.clone()));

        let mut cfg = AgentRunConfig::new(self.config.model.clone());
        cfg.auto_apply_edits = self.auto_apply;
        cfg.allow_check_commands = self.config.allow_check_commands;
        cfg.enable_public_apis_tools = self.config.public_apis_enabled;
        cfg.pinned_files = self.pinned_files.iter().cloned().collect();
        cfg.mcp_registry = Some(Arc::clone(&self.mcp_registry));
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
                UiMessage::ProviderModels {
                    provider,
                    result,
                    offline_local_models,
                } => {
                    if provider == self.config.provider {
                        self.models_loading = false;
                        match result {
                            Ok(models) => {
                                let count = models.len();
                                if !models.is_empty() && !models.contains(&self.config.model) {
                                    self.config.model = models[0].clone();
                                    self.persist_config();
                                }
                                self.available_models = models;
                                self.editing_api_key = false;
                                self.models_status = if count > 0 {
                                    format!("● {count} {provider} model(s) ready")
                                } else {
                                    format!("● {provider} online (no models listed)")
                                };
                            }
                            Err(err) => {
                                if provider == "ollama" && !offline_local_models.is_empty() {
                                    let count = offline_local_models.len();
                                    if !offline_local_models.contains(&self.config.model) {
                                        self.config.model = offline_local_models[0].clone();
                                        self.persist_config();
                                    }
                                    self.available_models = offline_local_models;
                                    self.models_status = format!(
                                        "○ {count} local model(s) installed (start Ollama to chat)"
                                    );
                                } else if provider == "ollama" {
                                    self.available_models.clear();
                                    self.models_status =
                                        "○ Ollama offline — start Ollama or paste a cloud API key"
                                            .to_string();
                                } else {
                                    self.available_models.clear();
                                    let short_err: String = err.chars().take(90).collect();
                                    self.models_status = format!("○ {short_err}");
                                }
                            }
                        }
                    }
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
                UiMessage::TerminalChunk(chunk) => {
                    self.terminal_output.push_str(&chunk);
                }
                UiMessage::TerminalDone { exit_code } => {
                    self.terminal_running = false;
                    self.terminal_stdin_tx = None;
                    self.terminal_kill_tx = None;
                    self.terminal_output
                        .push_str(&format!("\n[exit {exit_code}]\n"));
                }
                UiMessage::Lsp(ev) => match ev {
                    LspEvent::ServerReady {
                        language_id,
                        command,
                    } => {
                        let label = format!("{language_id}:{command}");
                        if !self.lsp_servers_ready.contains(&label) {
                            self.lsp_servers_ready.push(label);
                        }
                        self.status_banner = format!("LSP ready ({command})");
                    }
                    LspEvent::DiagnosticsUpdated {
                        path, diagnostics, ..
                    } => {
                        if diagnostics.is_empty() {
                            self.lsp_diagnostics.remove(&path);
                        } else {
                            self.lsp_diagnostics.insert(path, diagnostics);
                        }
                    }
                },
                UiMessage::McpStatus(snapshot) => {
                    let tool_count = snapshot.tools.len();
                    if tool_count > 0 {
                        self.status_banner = format!("MCP ready ({tool_count} tools)");
                    }
                    self.mcp_status = snapshot;
                }
                UiMessage::DapStarted(client) => {
                    self.dap_client = Some(client);
                    self.dap_log.push_str("[dap] Session started.\n");
                    self.status_banner = "DAP session active".to_string();
                }
                UiMessage::Dap(ev) => match ev {
                    DapEvent::Initialized => {
                        self.dap_log.push_str("[dap] Adapter initialized.\n");
                    }
                    DapEvent::Stopped { reason, thread_id } => {
                        self.dap_stopped_thread = Some(thread_id);
                        self.dap_log.push_str(&format!(
                            "[dap] Stopped ({reason}) on thread {thread_id}.\n"
                        ));
                        if let Some(client) = self.dap_client.clone() {
                            let tx = self.tx.clone();
                            let c = ctx.clone();
                            self.rt.spawn(async move {
                                if let Ok(frames) = client.stack_trace(thread_id).await {
                                    let _ = tx.send(UiMessage::Dap(DapEvent::StackFrames(frames)));
                                    c.request_repaint();
                                }
                            });
                        }
                    }
                    DapEvent::Output(text) => {
                        self.dap_log.push_str(&text);
                    }
                    DapEvent::StackFrames(frames) => {
                        self.dap_frames = frames;
                    }
                    DapEvent::Terminated => {
                        self.dap_client = None;
                        self.dap_stopped_thread = None;
                        self.dap_log.push_str("[dap] Session terminated.\n");
                    }
                    DapEvent::Error(err) => {
                        self.dap_log.push_str(&format!("[dap error] {err}\n"));
                    }
                },
                UiMessage::PublicApisSynced(res) => {
                    self.public_apis_syncing = false;
                    match res {
                        Ok(cat) => {
                            let count = cat.entries.len();
                            self.public_apis_catalog = Some(cat);
                            self.public_apis_status = format!("Synced {count} public APIs");
                            self.status_banner = format!("Public APIs Hub: {count} APIs cached");
                        }
                        Err(err) => {
                            self.public_apis_status = format!("Using starter set ({err})");
                            self.status_banner = format!("Public APIs sync failed: {err}");
                        }
                    }
                }
                UiMessage::PublicApiProbed(res) => {
                    self.public_apis_probing = false;
                    match res {
                        Ok(probe) => {
                            let trunc = if probe.truncated { " (truncated)" } else { "" };
                            self.public_apis_probe_output = Some(format!(
                                "HTTP {} · {}{}\n{}",
                                probe.status, probe.content_type, trunc, probe.body_preview
                            ));
                        }
                        Err(err) => {
                            self.public_apis_probe_output = Some(format!("Probe error: {err}"));
                        }
                    }
                }
            }
        }
    }

    fn sync_public_apis_async(&mut self, ctx: egui::Context) {
        if self.public_apis_syncing {
            return;
        }
        self.public_apis_syncing = true;
        self.public_apis_status = "Syncing public-apis/public-apis...".to_string();
        let tx = self.tx.clone();
        let root = self.root.clone();
        self.rt.spawn(async move {
            let res = PublicApisCatalog::sync_from_github(&root).await;
            let _ = tx.send(UiMessage::PublicApisSynced(res));
            ctx.request_repaint();
        });
    }

    fn probe_public_api_async(&mut self, url: String, ctx: egui::Context) {
        self.public_apis_probing = true;
        self.public_apis_probe_output = Some(format!("Probing {url}..."));
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let res = probe_public_api(&url).await;
            let _ = tx.send(UiMessage::PublicApiProbed(res));
            ctx.request_repaint();
        });
    }

    fn start_dap_session(&mut self, ctx: egui::Context) {
        let active_rel = self
            .active_tab
            .and_then(|i| self.tabs.get(i))
            .map(|t| t.path.clone())
            .unwrap_or_default();
        let target = if self.dap_program_input.trim().is_empty() {
            active_rel.clone()
        } else {
            self.dap_program_input.trim().to_string()
        };
        if target.is_empty() {
            self.dap_log
                .push_str("[dap] Open a file or enter a target path first.\n");
            return;
        }
        let Some((adapter, args)) = default_dap_adapter_for_file(&target) else {
            self.dap_log.push_str(&format!(
                "[dap] No default debug adapter for `{target}` (supports .rs/.c/.cpp via lldb-dap, .py via debugpy, .go via dlv).\n"
            ));
            return;
        };

        let adapter_cmd = adapter.to_string();
        let adapter_args: Vec<String> = args.into_iter().map(String::from).collect();
        let root = self.root.clone();
        let full_target = root.join(&target).to_string_lossy().to_string();
        let breakpoints = self.dap_breakpoints.clone();
        let tx_ui = self.tx.clone();

        self.dap_log.push_str(&format!(
            "[dap] Launching `{adapter_cmd}` for `{target}`...\n"
        ));

        self.rt.spawn(async move {
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
            let tx_fwd = tx_ui.clone();
            let ctx_fwd = ctx.clone();
            tokio::spawn(async move {
                while let Some(ev) = ev_rx.recv().await {
                    let _ = tx_fwd.send(UiMessage::Dap(ev));
                    ctx_fwd.request_repaint();
                }
            });

            match DapClient::spawn(&adapter_cmd, &adapter_args, &root, ev_tx).await {
                Ok(client) => {
                    let client = Arc::new(client);
                    if let Err(err) = client.initialize(&adapter_cmd).await {
                        let _ = tx_ui.send(UiMessage::Dap(DapEvent::Error(err)));
                        ctx.request_repaint();
                        return;
                    }
                    let mut grouped: HashMap<String, Vec<usize>> = HashMap::new();
                    for (rel, line) in breakpoints {
                        let abs = root.join(rel).to_string_lossy().to_string();
                        grouped.entry(abs).or_default().push(line);
                    }
                    for (path, lines) in grouped {
                        let _ = client.set_breakpoints(&path, &lines).await;
                    }
                    if let Err(err) = client.launch(&full_target).await {
                        let _ = tx_ui.send(UiMessage::Dap(DapEvent::Error(err)));
                        ctx.request_repaint();
                        return;
                    }
                    let _ = client.configuration_done().await;
                    let _ = tx_ui.send(UiMessage::DapStarted(client));
                    ctx.request_repaint();
                }
                Err(err) => {
                    let _ = tx_ui.send(UiMessage::Dap(DapEvent::Error(err)));
                    ctx.request_repaint();
                }
            }
        });
    }

    fn connect_mcp_async(&self, ctx: egui::Context) {
        if self.mcp_registry.configured_server_count() == 0 {
            return;
        }
        let registry = Arc::clone(&self.mcp_registry);
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let snap = registry.connect_all().await;
            let _ = tx.send(UiMessage::McpStatus(snap));
            ctx.request_repaint();
        });
    }

    fn reload_mcp_async(&mut self, ctx: egui::Context) {
        let registry = Arc::clone(&self.mcp_registry);
        let tx = self.tx.clone();
        self.status_banner = "Reloading .mcp.json servers...".to_string();
        self.rt.spawn(async move {
            let snap = registry.reload_and_connect().await;
            let _ = tx.send(UiMessage::McpStatus(snap));
            ctx.request_repaint();
        });
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let save_pressed = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::S));
        let inline_pressed = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::I));
        let new_file_pressed = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::N));
        let cmd_palette_pressed = ctx.input(|i| {
            i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::P)
        });
        let quick_open_pressed = ctx.input(|i| {
            i.modifiers.command && !i.modifiers.shift && i.key_pressed(egui::Key::P)
        });
        let find_pressed = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::F));
        let sidebar_pressed = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::B));
        let settings_pressed = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Comma));
        let term_pressed = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Backtick));
        let run_pressed = ctx.input(|i| i.key_pressed(egui::Key::F5));

        if save_pressed {
            self.save_active_tab(ctx);
        }
        if inline_pressed && self.active_tab.is_some() {
            self.show_inline_bar = !self.show_inline_bar;
        }
        if new_file_pressed {
            self.show_sidebar = true;
            self.sidebar_tab = SidebarTab::Files;
            self.create_target = Some(CreateTarget::File);
            self.create_input_focus = true;
        }
        if cmd_palette_pressed {
            self.show_command_palette = !self.show_command_palette;
            if self.show_command_palette {
                self.command_palette_query.clear();
                self.command_palette_focus = true;
            }
        }
        if quick_open_pressed {
            self.show_quick_open = !self.show_quick_open;
            if self.show_quick_open {
                self.quick_open_query.clear();
                self.quick_open_selected = 0;
                self.quick_open_focus = true;
            }
        }
        if find_pressed && self.active_tab.is_some() {
            self.show_find_bar = !self.show_find_bar;
            if self.show_find_bar {
                self.find_focus = true;
            }
        }
        if sidebar_pressed {
            self.show_sidebar = !self.show_sidebar;
        }
        if settings_pressed {
            self.show_settings_modal = !self.show_settings_modal;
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

        // Live-adapt when OS theme switches in System Default mode.
        if self.theme == ThemeId::System {
            let expected = self.theme.palette(ctx.system_theme());
            if expected.is_dark != self.palette.is_dark {
                self.palette = apply_theme(ctx, self.theme);
            }
        }
        let pal = self.palette;

        // Slim VS Code / Zed-style Top Command Bar
        egui::TopBottomPanel::top("top_bar")
            .frame(egui::Frame::default().fill(pal.panel).inner_margin(6))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(tex) = &self.logo_texture {
                        let logo_resp = ui
                            .add(
                                egui::Image::new((tex.id(), egui::vec2(24.0, 24.0)))
                                    .sense(egui::Sense::click()),
                            )
                            .on_hover_text("GoDeep — Pure-Rust, GPU-Accelerated AI IDE");
                        if logo_resp.clicked() {
                            self.show_command_palette = true;
                            self.command_palette_query.clear();
                            self.command_palette_focus = true;
                        }
                    }
                    ui.add_space(4.0);

                    let ws_name = self
                        .root
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("Workspace");
                    if workspace_switcher_button(
                        ui,
                        ws_name,
                        pal,
                        &format!(
                            "Current workspace: {}\nClick to open another folder",
                            self.root.display()
                        ),
                    )
                    .clicked()
                    {
                        self.browse_workspace_async(ctx.clone());
                    }

                    if toolbar_icon_button(
                        ui,
                        ToolbarIcon::Refresh,
                        pal,
                        "Reindex workspace files & symbols",
                    )
                    .clicked()
                    {
                        self.reindex_workspace(ctx);
                    }

                    ui.add_space(8.0);
                    let palette_shortcut = format!("{}+Shift+P", self.platform.primary_modifier);
                    if command_palette_bar_button(
                        ui,
                        "Search files or run commands...",
                        &palette_shortcut,
                        pal,
                    )
                    .clicked()
                    {
                        self.show_command_palette = true;
                        self.command_palette_query.clear();
                        self.command_palette_focus = true;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ai_spark_toggle_button(
                            ui,
                            self.show_agent_panel,
                            pal,
                            "Toggle AI Agent Composer panel",
                        )
                        .clicked()
                        {
                            self.show_agent_panel = !self.show_agent_panel;
                        }

                        let term_label = format!("Terminal ({}+`)", self.platform.primary_modifier);
                        if ui.selectable_label(self.show_terminal, term_label).clicked() {
                            self.show_terminal = !self.show_terminal;
                        }

                        let all_diags = self.all_lsp_diagnostics();
                        let error_count = all_diags
                            .iter()
                            .filter(|d| d.severity == DiagnosticSeverity::Error)
                            .count();
                        let prob_color = if error_count > 0 {
                            pal.red
                        } else if !all_diags.is_empty() {
                            pal.amber
                        } else {
                            pal.muted
                        };
                        let prob_label = RichText::new(format!("Problems ({})", all_diags.len()))
                            .color(prob_color);
                        if ui.selectable_label(self.show_problems, prob_label).clicked() {
                            self.show_problems = !self.show_problems;
                        }

                        // Enterprise modules stay hidden by default (Full Core IDE first).
                        // Users can opt in via Settings -> Enterprise Features or Command Palette.
                        if self.config.show_enterprise_features {
                            ui.separator();
                            let org_color = if self.org_pack.policy.is_some() {
                                pal.green
                            } else {
                                pal.muted
                            };
                            if ui
                                .selectable_label(
                                    self.show_org_modal,
                                    RichText::new("Org").color(org_color),
                                )
                                .on_hover_text("Organization Pack (org-pack.toml) & Seat License")
                                .clicked()
                            {
                                self.show_org_modal = !self.show_org_modal;
                            }
                            let team_color = if self.comms.is_dormant() {
                                pal.muted
                            } else {
                                pal.green
                            };
                            if ui
                                .selectable_label(
                                    self.show_team_modal,
                                    RichText::new("Team").color(team_color),
                                )
                                .on_hover_text("Dormant-until-invoked Team Chat & LiveKit Huddles")
                                .clicked()
                            {
                                self.show_team_modal = !self.show_team_modal;
                            }
                            let inbox_unresolved = self.work_inbox.unresolved_count();
                            let inbox_color = if self.work_inbox.urgent_unresolved_count() > 0 {
                                pal.red
                            } else if inbox_unresolved > 0 {
                                pal.amber
                            } else {
                                pal.muted
                            };
                            if ui
                                .selectable_label(
                                    self.show_inbox_modal,
                                    RichText::new(format!("Inbox ({inbox_unresolved})"))
                                        .color(inbox_color),
                                )
                                .on_hover_text("Actionable Work Inbox")
                                .clicked()
                            {
                                self.show_inbox_modal = !self.show_inbox_modal;
                            }
                        }
                    });
                });
            });

        // Bottom status bar
        egui::TopBottomPanel::bottom("status_bar")
            .frame(egui::Frame::default().fill(pal.panel).inner_margin(5))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.git_is_repo && !self.git_branch.is_empty() {
                        let (br_rect, _) = ui
                            .allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                        paint_git_branch_glyph(ui.painter(), br_rect, pal.accent);
                        ui.label(
                            RichText::new(&self.git_branch)
                                .monospace()
                                .size(11.5)
                                .color(pal.accent),
                        );
                        ui.separator();
                    }
                    ui.label(
                        RichText::new(&self.status_banner)
                            .monospace()
                            .size(11.5)
                            .color(pal.muted),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let counts = self.index.as_ref().map_or_else(
                            || "no index".to_string(),
                            |i| format!("{} files · {} syms", i.file_count(), i.symbol_count()),
                        );
                        let active_meta = self
                            .active_tab
                            .and_then(|i| self.tabs.get(i))
                            .map(|t| {
                                let lines = t.content.lines().count().max(1);
                                let lang = display_language_for_path(&t.path);
                                format!("{lang} · {lines} ln · UTF-8 · ")
                            })
                            .unwrap_or_default();
                        ui.label(
                            RichText::new(format!(
                                "{active_meta}{} · {}/{} · {}",
                                self.theme.label(),
                                self.platform.os,
                                self.platform.arch,
                                counts
                            ))
                            .monospace()
                            .size(11.5)
                            .color(pal.muted),
                        );
                    });
                });
            });

        // Left Activity Bar (VS Code-style Vector Icon Rail)
        egui::SidePanel::left("activity_bar")
            .resizable(false)
            .exact_width(48.0)
            .frame(egui::Frame::default().fill(pal.rail).inner_margin(4))
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(2.0);
                    let git_dot = if !self.git_changed.is_empty() {
                        Some(pal.amber)
                    } else {
                        None
                    };
                    let rail_items: &[(SidebarTab, ActivityIcon, &str, Option<Color32>)] = &[
                        (SidebarTab::Files, ActivityIcon::Explorer, "Explorer (Ctrl+B)", None),
                        (SidebarTab::Search, ActivityIcon::Search, "Search Workspace", None),
                        (SidebarTab::Git, ActivityIcon::Git, "Source Control", git_dot),
                        (
                            SidebarTab::Checkpoints,
                            ActivityIcon::History,
                            "Undo Checkpoints",
                            None,
                        ),
                        (
                            SidebarTab::Marketplace,
                            ActivityIcon::Extensions,
                            "Extensions Marketplace",
                            None,
                        ),
                    ];
                    for &(tab, icon, tip, dot) in rail_items {
                        let active = self.show_sidebar && self.sidebar_tab == tab;
                        if activity_rail_button(ui, icon, active, None, pal, tip, dot).clicked() {
                            if active {
                                self.show_sidebar = false;
                            } else {
                                self.show_sidebar = true;
                                self.sidebar_tab = tab;
                                if tab == SidebarTab::Git {
                                    self.refresh_git_async(ctx.clone());
                                }
                            }
                        }
                        ui.add_space(4.0);
                    }

                    let dbg_active = self.show_debug_drawer || self.dap_client.is_some();
                    let dbg_override = self.dap_client.is_some().then_some(pal.green);
                    let dbg_dot = self.dap_client.is_some().then_some(pal.green);
                    if activity_rail_button(
                        ui,
                        ActivityIcon::Debug,
                        dbg_active,
                        dbg_override,
                        pal,
                        "Toggle DAP Debugger",
                        dbg_dot,
                    )
                    .clicked()
                    {
                        self.show_debug_drawer = !self.show_debug_drawer;
                    }

                    ui.allocate_ui_with_layout(
                        ui.available_size(),
                        egui::Layout::bottom_up(egui::Align::Center),
                        |ui| {
                            ui.add_space(2.0);
                            if activity_rail_button(
                                ui,
                                ActivityIcon::Settings,
                                self.show_settings_modal,
                                None,
                                pal,
                                &format!(
                                    "Settings, Themes & Integrations ({}+,)",
                                    self.platform.primary_modifier
                                ),
                                None,
                            )
                            .clicked()
                            {
                                self.show_settings_modal = !self.show_settings_modal;
                            }
                        },
                    );
                });
            });

        // Collapsible Left Sidebar: Explorer | Search | Git | Undo | Settings
        if self.show_sidebar {
            egui::SidePanel::left("left_sidebar")
                .default_width(260.0)
                .min_width(200.0)
                .frame(egui::Frame::default().fill(pal.panel).inner_margin(8))
                .show(ctx, |ui| {
                    let section_title = match self.sidebar_tab {
                        SidebarTab::Files => "EXPLORER",
                        SidebarTab::Search => "SEARCH",
                        SidebarTab::Git => "SOURCE CONTROL",
                        SidebarTab::Checkpoints => "UNDO CHECKPOINTS",
                        SidebarTab::Marketplace => "EXTENSIONS MARKETPLACE",
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(section_title)
                                .strong()
                                .size(11.0)
                                .color(pal.muted),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button("×")
                                .on_hover_text("Hide sidebar (Ctrl+B)")
                                .clicked()
                            {
                                self.show_sidebar = false;
                            }
                        });
                    });
                    ui.separator();

                    match self.sidebar_tab {
                    SidebarTab::Files => {
                        // Clean VS Code-style Explorer action toolbar
                        ui.horizontal(|ui| {
                            let ws_title = self
                                .root
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("WORKSPACE")
                                .to_ascii_uppercase();
                            ui.label(
                                RichText::new(ws_title)
                                    .strong()
                                    .size(11.0)
                                    .color(pal.text),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if toolbar_icon_button(
                                        ui,
                                        ToolbarIcon::CollapseAll,
                                        pal,
                                        "Collapse all folders",
                                    )
                                    .clicked()
                                    {
                                        self.expanded_dirs.clear();
                                    }

                                    let expand_tip = match &self.selected_dir {
                                        Some(dir) => {
                                            format!("Expand `{dir}` (and subfolders)")
                                        }
                                        None => "Expand all folders".to_string(),
                                    };
                                    if toolbar_icon_button(
                                        ui,
                                        ToolbarIcon::ExpandTree,
                                        pal,
                                        &expand_tip,
                                    )
                                    .clicked()
                                    {
                                        if let Some(dir) = self.selected_dir.clone() {
                                            self.expanded_dirs.insert(dir.clone());
                                            let prefix = format!("{dir}/");
                                            for d in collect_all_dir_keys(&self.cached_indexed_files)
                                            {
                                                if d.starts_with(&prefix) {
                                                    self.expanded_dirs.insert(d);
                                                }
                                            }
                                        } else {
                                            for d in collect_all_dir_keys(&self.cached_indexed_files)
                                            {
                                                self.expanded_dirs.insert(d);
                                            }
                                        }
                                    }

                                    if toolbar_icon_button(
                                        ui,
                                        ToolbarIcon::NewFolder,
                                        pal,
                                        "New Folder",
                                    )
                                    .clicked()
                                    {
                                        self.create_target = Some(CreateTarget::Folder);
                                        self.create_path_input = self
                                            .selected_dir
                                            .as_ref()
                                            .map(|d| format!("{d}/"))
                                            .unwrap_or_default();
                                        self.create_input_focus = true;
                                    }

                                    let new_file_tip = format!(
                                        "New File ({}+N)",
                                        self.platform.primary_modifier
                                    );
                                    if toolbar_icon_button(
                                        ui,
                                        ToolbarIcon::NewFile,
                                        pal,
                                        &new_file_tip,
                                    )
                                    .clicked()
                                    {
                                        self.create_target = Some(CreateTarget::File);
                                        self.create_path_input = self
                                            .selected_dir
                                            .as_ref()
                                            .map(|d| format!("{d}/"))
                                            .unwrap_or_default();
                                        self.create_input_focus = true;
                                    }
                                },
                            );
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
                            if self.create_input_focus {
                                resp.request_focus();
                                self.create_input_focus = false;
                            }
                            ui.horizontal(|ui| {
                                let enter = resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                                if ui.small_button(RichText::new("Create").color(GREEN)).clicked()
                                    || enter
                                {
                                    let rel = std::mem::take(&mut self.create_path_input);
                                    self.create_target = None;
                                    self.create_input_focus = false;
                                    self.create_workspace_entry(target, &rel, ctx);
                                }
                                if ui.small_button("Cancel").clicked() || esc {
                                    self.create_path_input.clear();
                                    self.create_target = None;
                                    self.create_input_focus = false;
                                }
                            });
                            ui.add_space(4.0);
                        }

                        if let Some(old_path) = self.rename_source.clone() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!("Rename {old_path}"))
                                    .size(11.0)
                                    .color(ACCENT),
                            );
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.rename_input)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("New relative path..."),
                            );
                            ui.horizontal(|ui| {
                                let enter = resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                if ui.small_button(RichText::new("Rename").color(GREEN)).clicked()
                                    || enter
                                {
                                    let new_rel = std::mem::take(&mut self.rename_input);
                                    self.rename_source = None;
                                    self.rename_workspace_file(&old_path, &new_rel, ctx);
                                }
                                if ui.small_button("Cancel").clicked() {
                                    self.rename_input.clear();
                                    self.rename_source = None;
                                }
                            });
                            ui.add_space(4.0);
                        }

                        if let Some(del_path) = self.delete_confirm_path.clone() {
                            ui.add_space(4.0);
                            egui::Frame::group(ui.style())
                                .fill(pal.card)
                                .inner_margin(6)
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!("Delete {del_path}?"))
                                            .size(11.5)
                                            .color(AMBER)
                                            .strong(),
                                    );
                                    ui.horizontal(|ui| {
                                        if ui
                                            .small_button(
                                                RichText::new("Confirm Delete").color(RED).strong(),
                                            )
                                            .clicked()
                                        {
                                            self.delete_confirm_path = None;
                                            self.delete_workspace_file(&del_path, ctx);
                                        }
                                        if ui.small_button("Cancel").clicked() {
                                            self.delete_confirm_path = None;
                                        }
                                    });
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

                        let active_path = self
                            .active_tab
                            .and_then(|i| self.tabs.get(i))
                            .map(|t| t.path.clone());
                        let mut clicked_path = None;
                        let mut context_pin = None;
                        let mut context_rename = None;
                        let mut context_delete = None;

                        let mut context_new_in_dir: Option<(CreateTarget, String)> = None;
                        let reserve_h = if self.show_outline && self.active_tab.is_some() {
                            190.0
                        } else if self.show_skills_drawer {
                            135.0
                        } else {
                            44.0
                        };
                        egui::ScrollArea::vertical()
                            .id_salt("file_tree_scroll")
                            .auto_shrink([false, false])
                            .max_height((ui.available_height() - reserve_h).max(140.0))
                            .show(ui, |ui| {
                                if !filter.is_empty() {
                                    for path in self
                                        .cached_indexed_files
                                        .iter()
                                        .filter(|p| p.to_ascii_lowercase().contains(&filter))
                                        .take(400)
                                    {
                                        let selected =
                                            active_path.as_deref() == Some(path.as_str());
                                        let resp = ui.selectable_label(
                                            selected,
                                            RichText::new(path).size(12.0),
                                        );
                                        if resp.clicked() {
                                            clicked_path = Some(path.clone());
                                        }
                                        resp.context_menu(|ui| {
                                            if ui.button("Open").clicked() {
                                                clicked_path = Some(path.clone());
                                                ui.close_menu();
                                            }
                                            if ui.button("Pin to Agent (@file)").clicked() {
                                                context_pin = Some(path.clone());
                                                ui.close_menu();
                                            }
                                            ui.separator();
                                            if ui.button("Rename...").clicked() {
                                                context_rename = Some(path.clone());
                                                ui.close_menu();
                                            }
                                            if ui
                                                .button(RichText::new("Delete").color(pal.red))
                                                .clicked()
                                            {
                                                context_delete = Some(path.clone());
                                                ui.close_menu();
                                            }
                                        });
                                    }
                                } else {
                                    render_file_tree(
                                        ui,
                                        &self.cached_file_tree,
                                        "",
                                        0,
                                        active_path.as_deref(),
                                        &mut self.expanded_dirs,
                                        &mut self.selected_dir,
                                        pal,
                                        &mut clicked_path,
                                        &mut context_pin,
                                        &mut context_rename,
                                        &mut context_delete,
                                        &mut context_new_in_dir,
                                    );
                                }
                            });

                        if let Some((target, dir)) = context_new_in_dir {
                            self.expanded_dirs.insert(dir.clone());
                            self.selected_dir = Some(dir.clone());
                            self.create_target = Some(target);
                            self.create_path_input = format!("{dir}/");
                            self.create_input_focus = true;
                        }

                        if let Some(p) = clicked_path {
                            self.open_file(&p);
                        }
                        if let Some(p) = context_pin {
                            self.pinned_files.insert(p);
                        }
                        if let Some(p) = context_rename {
                            self.rename_input = p.clone();
                            self.rename_source = Some(p);
                            self.delete_confirm_path = None;
                            self.create_target = None;
                        }
                        if let Some(p) = context_delete {
                            self.delete_confirm_path = Some(p);
                            self.rename_source = None;
                            self.create_target = None;
                        }

                        // Collapsible Rules & Skills accordion (tucked cleanly out of the way)
                        ui.add_space(4.0);
                        ui.separator();
                        let total_rules_skills =
                            self.context.rules.len() + self.context.skills.len();
                        let arrow = if self.show_skills_drawer { "v" } else { ">" };
                        if ui
                            .selectable_label(
                                false,
                                RichText::new(format!(
                                    "{arrow} RULES & SKILLS ({total_rules_skills})"
                                ))
                                .strong()
                                .size(10.5)
                                .color(pal.muted),
                            )
                            .clicked()
                        {
                            self.show_skills_drawer = !self.show_skills_drawer;
                        }
                        if self.show_skills_drawer {
                            ui.add_space(2.0);
                            ui.horizontal_wrapped(|ui| {
                                for rule in &self.context.rules {
                                    if ui
                                        .small_button(
                                            RichText::new(&rule.name).color(pal.green).monospace(),
                                        )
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
                                            .color(pal.accent),
                                    );
                                }
                            });
                        }

                        // Symbol Outline for active file (v1.0)
                        if self.show_outline {
                            if let Some(active_rel) = self
                                .active_tab
                                .and_then(|i| self.tabs.get(i))
                                .map(|t| t.path.clone())
                            {
                                let file_syms: Vec<SymbolChunk> = self
                                    .index
                                    .as_ref()
                                    .and_then(|idx| {
                                        idx.get_file(Path::new(&active_rel))
                                            .or_else(|| {
                                                idx.get_file(&PathBuf::from(
                                                    active_rel.replace('/', std::path::MAIN_SEPARATOR_STR),
                                                ))
                                            })
                                    })
                                    .map(|f| f.symbols.clone())
                                    .unwrap_or_default();
                                if !file_syms.is_empty() {
                                    ui.add_space(6.0);
                                    ui.separator();
                                    ui.label(
                                        RichText::new(format!("OUTLINE ({})", file_syms.len()))
                                            .strong()
                                            .size(10.5)
                                            .color(pal.muted),
                                    );
                                    egui::ScrollArea::vertical()
                                        .id_salt("outline_scroll")
                                        .max_height(130.0)
                                        .show(ui, |ui| {
                                            for sym in &file_syms {
                                                let kind = format!("{:?}", sym.kind)
                                                    .to_ascii_lowercase();
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new(format!("{kind:<6}"))
                                                            .monospace()
                                                            .size(10.5)
                                                            .color(pal.accent),
                                                    );
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{} :{}",
                                                            sym.symbol_name, sym.start_line
                                                        ))
                                                        .monospace()
                                                        .size(11.0)
                                                        .color(pal.text),
                                                    );
                                                });
                                            }
                                        });
                                }
                            }
                        }
                    }

                    SidebarTab::Marketplace => {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.marketplace_query)
                                .desired_width(f32::INFINITY)
                                .hint_text("Search MCP, themes, LSPs, skills..."),
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            for &f in MarketplaceFilter::ALL {
                                ui.selectable_value(&mut self.marketplace_filter, f, f.label());
                            }
                        });
                        ui.separator();

                        let query = self.marketplace_query.trim().to_ascii_lowercase();
                        let catalog = builtin_catalog();
                        let mut theme_to_apply: Option<ThemeId> = None;
                        let mut mcp_install: Option<(&'static str, &'static str, &'static [&'static str])> = None;
                        let mut mcp_remove: Option<&'static str> = None;
                        let mut skill_install: Option<(&'static str, &'static str)> = None;
                        let mut skill_remove: Option<&'static str> = None;
                        let mut terminal_install_cmd: Option<String> = None;
                        let mut toggle_public_apis: Option<bool> = None;
                        let mut trigger_public_apis_sync = false;
                        let mut api_url_to_probe: Option<String> = None;
                        let mut api_prompt_for_agent: Option<String> = None;

                        egui::ScrollArea::vertical()
                            .id_salt("marketplace_scroll")
                            .show(ui, |ui| {
                                for entry in &catalog {
                                    if !self.marketplace_filter.matches(entry.kind) {
                                        continue;
                                    }
                                    if !query.is_empty()
                                        && !entry.name.to_ascii_lowercase().contains(&query)
                                        && !entry.description.to_ascii_lowercase().contains(&query)
                                        && !entry.author.to_ascii_lowercase().contains(&query)
                                    {
                                        continue;
                                    }

                                    egui::Frame::group(ui.style())
                                        .fill(pal.card)
                                        .inner_margin(8)
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(entry.name)
                                                        .strong()
                                                        .size(12.0)
                                                        .color(pal.text),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        ui.label(
                                                            RichText::new(entry.kind.badge())
                                                                .monospace()
                                                                .size(10.0)
                                                                .color(pal.accent),
                                                        );
                                                    },
                                                );
                                            });
                                            ui.label(
                                                RichText::new(entry.description)
                                                    .size(11.0)
                                                    .color(pal.muted),
                                            );
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(format!("by {}", entry.author))
                                                        .size(10.5)
                                                        .color(pal.muted),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| match &entry.payload {
                                                        ExtensionPayload::PublicApisPlugin => {
                                                            if self.config.public_apis_enabled {
                                                                if ui
                                                                    .small_button(
                                                                        RichText::new("Disable")
                                                                            .color(pal.red),
                                                                    )
                                                                    .on_hover_text("Disable plugin (0 Agent prompt tokens)")
                                                                    .clicked()
                                                                {
                                                                    toggle_public_apis = Some(false);
                                                                }
                                                                if ui
                                                                    .add_enabled(
                                                                        !self.public_apis_syncing,
                                                                        egui::Button::new(
                                                                            RichText::new(if self.public_apis_syncing {
                                                                                "Syncing..."
                                                                            } else {
                                                                                "Sync"
                                                                            })
                                                                            .size(11.0),
                                                                        )
                                                                        .small(),
                                                                    )
                                                                    .on_hover_text("Refresh full 1,400+ catalog from public-apis/public-apis")
                                                                    .clicked()
                                                                {
                                                                    trigger_public_apis_sync = true;
                                                                }
                                                                let count = self
                                                                    .public_apis_catalog
                                                                    .as_ref()
                                                                    .map(|c| c.entries.len())
                                                                    .unwrap_or(0);
                                                                ui.label(
                                                                    RichText::new(format!("On ({count})"))
                                                                        .size(10.5)
                                                                        .color(pal.green),
                                                                );
                                                            } else if ui
                                                                .small_button(
                                                                    RichText::new("Enable")
                                                                        .color(pal.green)
                                                                        .strong(),
                                                                )
                                                                .on_hover_text("Enable opt-in Public APIs Hub & Agent tools")
                                                                .clicked()
                                                            {
                                                                toggle_public_apis = Some(true);
                                                            }
                                                        }
                                                        ExtensionPayload::McpServer {
                                                            server_key,
                                                            command,
                                                            args,
                                                        } => {
                                                            if is_mcp_server_installed(
                                                                &self.root, server_key,
                                                            ) {
                                                                if ui
                                                                    .small_button(
                                                                        RichText::new("Remove")
                                                                            .color(pal.red),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    mcp_remove = Some(*server_key);
                                                                }
                                                                ui.label(
                                                                    RichText::new("Installed ✓")
                                                                        .size(10.5)
                                                                        .color(pal.green),
                                                                );
                                                            } else if ui
                                                                .small_button(
                                                                    RichText::new("Install")
                                                                        .color(pal.green)
                                                                        .strong(),
                                                                )
                                                                .clicked()
                                                            {
                                                                mcp_install =
                                                                    Some((*server_key, *command, *args));
                                                            }
                                                        }
                                                        ExtensionPayload::Theme { theme } => {
                                                            if self.theme == *theme {
                                                                ui.label(
                                                                    RichText::new("Active ✓")
                                                                        .size(10.5)
                                                                        .color(pal.green),
                                                                );
                                                            } else if ui
                                                                .small_button(
                                                                    RichText::new("Apply")
                                                                        .color(pal.accent)
                                                                        .strong(),
                                                                )
                                                                .clicked()
                                                            {
                                                                theme_to_apply = Some(*theme);
                                                            }
                                                        }
                                                        ExtensionPayload::LanguageLsp {
                                                            binary,
                                                            install_cmd,
                                                        } => {
                                                            if is_binary_on_path(binary) {
                                                                ui.label(
                                                                    RichText::new("Installed ✓")
                                                                        .size(10.5)
                                                                        .color(pal.green),
                                                                );
                                                            } else if ui
                                                                .small_button(
                                                                    RichText::new("Install")
                                                                        .color(pal.accent)
                                                                        .strong(),
                                                                )
                                                                .on_hover_text(format!(
                                                                    "Runs `{install_cmd}` in integrated terminal"
                                                                ))
                                                                .clicked()
                                                            {
                                                                terminal_install_cmd =
                                                                    Some((*install_cmd).to_string());
                                                            }
                                                        }
                                                        ExtensionPayload::AgentSkill {
                                                            skill_dir,
                                                            skill_markdown,
                                                        } => {
                                                            if is_skill_installed(
                                                                &self.root, skill_dir,
                                                            ) {
                                                                if ui
                                                                    .small_button(
                                                                        RichText::new("Remove")
                                                                            .color(pal.red),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    skill_remove = Some(*skill_dir);
                                                                }
                                                                ui.label(
                                                                    RichText::new("Installed ✓")
                                                                        .size(10.5)
                                                                        .color(pal.green),
                                                                );
                                                            } else if ui
                                                                .small_button(
                                                                    RichText::new("Install")
                                                                        .color(pal.green)
                                                                        .strong(),
                                                                )
                                                                .clicked()
                                                            {
                                                                skill_install =
                                                                    Some((*skill_dir, *skill_markdown));
                                                            }
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(4.0);
                                }

                                // Inline Public APIs Explorer — shown ONLY when the opt-in plugin is enabled.
                                if self.config.public_apis_enabled {
                                    ui.add_space(6.0);
                                    ui.separator();
                                    ui.add_space(4.0);
                                    let total = self
                                        .public_apis_catalog
                                        .as_ref()
                                        .map(|c| c.entries.len())
                                        .unwrap_or(0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!("PUBLIC APIS ({total})"))
                                                .strong()
                                                .size(11.0)
                                                .color(pal.accent),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.checkbox(
                                                    &mut self.public_apis_no_auth_only,
                                                    RichText::new("No Auth").size(10.5),
                                                );
                                            },
                                        );
                                    });
                                    if !self.public_apis_status.is_empty() {
                                        ui.label(
                                            RichText::new(&self.public_apis_status)
                                                .size(10.0)
                                                .color(pal.muted),
                                        );
                                    }
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.public_apis_query)
                                            .desired_width(f32::INFINITY)
                                            .hint_text("Search weather, crypto, NASA, finance..."),
                                    );
                                    ui.add_space(4.0);

                                    if let Some(cat) = &self.public_apis_catalog {
                                        let hits = cat.search(
                                            &self.public_apis_query,
                                            None,
                                            self.public_apis_no_auth_only,
                                            10,
                                        );
                                        for api in hits {
                                            egui::Frame::group(ui.style())
                                                .fill(pal.panel)
                                                .inner_margin(6)
                                                .show(ui, |ui| {
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(&api.name)
                                                                .strong()
                                                                .size(11.5)
                                                                .color(pal.text),
                                                        );
                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(
                                                                egui::Align::Center,
                                                            ),
                                                            |ui| {
                                                                let auth_txt = if api.is_no_auth() {
                                                                    "No Auth"
                                                                } else {
                                                                    api.auth.as_str()
                                                                };
                                                                ui.label(
                                                                    RichText::new(auth_txt)
                                                                        .monospace()
                                                                        .size(9.5)
                                                                        .color(if api.is_no_auth() {
                                                                            pal.green
                                                                        } else {
                                                                            pal.amber
                                                                        }),
                                                                );
                                                            },
                                                        );
                                                    });
                                                    ui.label(
                                                        RichText::new(&api.description)
                                                            .size(10.5)
                                                            .color(pal.muted),
                                                    );
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(&api.category)
                                                                .size(9.5)
                                                                .color(pal.muted),
                                                        );
                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(
                                                                egui::Align::Center,
                                                            ),
                                                            |ui| {
                                                                if ui
                                                                    .small_button(
                                                                        RichText::new("Ask Agent")
                                                                            .color(pal.accent),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    api_prompt_for_agent = Some(format!(
                                                                        "Use the `{}` public API ({}, category: {}, auth: {}) — first probe it with `probe_api` to check the live response schema, then help me integrate it cleanly into this project.",
                                                                        api.name,
                                                                        api.url,
                                                                        api.category,
                                                                        if api.is_no_auth() { "None" } else { &api.auth }
                                                                    ));
                                                                }
                                                                if ui
                                                                    .add_enabled(
                                                                        !self.public_apis_probing,
                                                                        egui::Button::new(
                                                                            RichText::new("Test GET")
                                                                                .size(10.5),
                                                                        )
                                                                        .small(),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    api_url_to_probe =
                                                                        Some(api.url.clone());
                                                                }
                                                            },
                                                        );
                                                    });
                                                });
                                            ui.add_space(3.0);
                                        }
                                    }

                                    if let Some(preview) = &self.public_apis_probe_output {
                                        ui.add_space(4.0);
                                        egui::Frame::group(ui.style())
                                            .fill(pal.canvas)
                                            .inner_margin(6)
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new("LIVE PROBE OUTPUT")
                                                        .strong()
                                                        .size(9.5)
                                                        .color(pal.accent),
                                                );
                                                ui.label(
                                                    RichText::new(preview)
                                                        .monospace()
                                                        .size(10.0)
                                                        .color(pal.text),
                                                );
                                            });
                                    }
                                }
                            });

                        if let Some(enable) = toggle_public_apis {
                            self.config.public_apis_enabled = enable;
                            let _ = self.config.save(&self.root);
                            if enable {
                                self.public_apis_catalog =
                                    Some(PublicApisCatalog::load_or_starter(&self.root));
                                self.sync_public_apis_async(ctx.clone());
                                self.status_banner =
                                    "Public APIs Hub enabled (syncing catalog...)".to_string();
                            } else {
                                self.public_apis_catalog = None;
                                self.public_apis_probe_output = None;
                                self.public_apis_status.clear();
                                self.status_banner =
                                    "Public APIs Hub disabled (0 prompt tokens)".to_string();
                            }
                        }
                        if trigger_public_apis_sync {
                            self.sync_public_apis_async(ctx.clone());
                        }
                        if let Some(url) = api_url_to_probe {
                            self.probe_public_api_async(url, ctx.clone());
                        }
                        if let Some(prompt) = api_prompt_for_agent {
                            self.show_agent_panel = true;
                            self.agent_prompt = prompt;
                            self.status_banner =
                                "API prompt loaded in Agent Composer — press Ctrl+Enter to run"
                                    .to_string();
                        }

                        if let Some(theme) = theme_to_apply {
                            self.set_theme(theme, ctx);
                        }
                        if let Some((key, cmd, args)) = mcp_install {
                            match install_mcp_server(&self.root, key, cmd, args) {
                                Ok(()) => {
                                    self.status_banner =
                                        format!("Installed MCP `{key}` into .mcp.json");
                                    self.connect_mcp_async(ctx.clone());
                                }
                                Err(err) => self.status_banner = err,
                            }
                        }
                        if let Some(key) = mcp_remove {
                            match uninstall_mcp_server(&self.root, key) {
                                Ok(()) => {
                                    self.status_banner =
                                        format!("Removed MCP `{key}` from .mcp.json");
                                    self.connect_mcp_async(ctx.clone());
                                }
                                Err(err) => self.status_banner = err,
                            }
                        }
                        if let Some((dir, md)) = skill_install {
                            match install_agent_skill(&self.root, dir, md) {
                                Ok(()) => {
                                    self.reindex_workspace(ctx);
                                    self.status_banner = format!("Installed Agent Skill `{dir}`");
                                }
                                Err(err) => self.status_banner = err,
                            }
                        }
                        if let Some(dir) = skill_remove {
                            match uninstall_agent_skill(&self.root, dir) {
                                Ok(()) => {
                                    self.reindex_workspace(ctx);
                                    self.status_banner = format!("Removed Agent Skill `{dir}`");
                                }
                                Err(err) => self.status_banner = err,
                            }
                        }
                        if let Some(cmd) = terminal_install_cmd {
                            self.show_terminal = true;
                            self.status_banner = format!("Installing LSP via `{cmd}`...");
                            self.execute_shell_command_async(cmd, ctx.clone());
                        }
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

                    SidebarTab::Search => {
                        let search_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.search_query)
                                .desired_width(f32::INFINITY)
                                .hint_text("Search code & symbols..."),
                        );
                        if ui.button("Search").clicked()
                            || (search_resp.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        {
                            self.run_search();
                            self.show_search_drawer = false;
                        }
                        ui.separator();
                        let mut open_hit_path = None;
                        egui::ScrollArea::vertical()
                            .id_salt("sidebar_search_scroll")
                            .show(ui, |ui| {
                                if self.search_symbols.is_empty() && self.search_hits.is_empty() {
                                    ui.label(
                                        RichText::new("Enter a query above to search symbols and text across the workspace.")
                                            .size(11.5)
                                            .color(pal.muted),
                                    );
                                }
                                for sym in &self.search_symbols {
                                    let label = format!(
                                        "ƒ {} ({}:{})",
                                        sym.symbol_name,
                                        sym.path.display(),
                                        sym.start_line
                                    );
                                    if ui
                                        .selectable_label(
                                            false,
                                            RichText::new(label)
                                                .monospace()
                                                .size(11.5)
                                                .color(pal.accent),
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
                                        hit.preview.trim()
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
                                        .fill(pal.card)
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
        }

        // Right panel: Live Streaming AI Agent Composer (toggleable)
        if self.show_agent_panel {
            egui::SidePanel::right("agent_panel")
                .default_width(400.0)
                .min_width(300.0)
                .frame(egui::Frame::default().fill(pal.panel).inner_margin(8))
                .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("AGENT COMPOSER").strong().size(11.5).color(MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(&self.agent_status).monospace().color(ACCENT));
                    });
                });
                ui.separator();

                // Clean Provider & Model controls (auto-detects local Ollama & pasted API keys)
                let mut should_fetch_models = false;
                let provider_policy_err = self
                    .check_effective_provider(&self.config.provider)
                    .err()
                    .map(|e| e.to_string());
                let org_policy_source_tip = self
                    .org_pack
                    .policy_source
                    .as_ref()
                    .map(|p| format!("Restricted by {}", p.display()))
                    .unwrap_or_else(|| "Restricted by active organization policy".to_string());
                let is_cloud_byok = matches!(
                    self.config.provider.as_str(),
                    "openai" | "anthropic" | "gemini"
                );
                let is_custom_endpoint = self.config.provider == "openai_compatible";

                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("provider_select")
                        .selected_text(&self.config.provider)
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            for p in ["ollama", "gemini", "openai", "anthropic", "openai_compatible"]
                            {
                                let allowed = self.check_effective_provider(p).is_ok();
                                let label = if allowed {
                                    p.to_string()
                                } else {
                                    format!("{p} (blocked by org)")
                                };
                                ui.add_enabled_ui(allowed, |ui| {
                                    let resp = ui
                                        .selectable_value(
                                            &mut self.config.provider,
                                            p.to_string(),
                                            label,
                                        )
                                        .on_disabled_hover_text(&org_policy_source_tip);
                                    if resp.changed() {
                                        self.available_models.clear();
                                        self.models_status.clear();
                                        self.last_fetched_key.clear();
                                        self.persist_config();
                                        should_fetch_models = true;
                                    }
                                });
                            }
                        });

                    if !self.available_models.is_empty() {
                        egui::ComboBox::from_id_salt("model_select")
                            .selected_text(&self.config.model)
                            .width(185.0)
                            .show_ui(ui, |ui| {
                                let models = self.available_models.clone();
                                for m in models {
                                    if ui
                                        .selectable_value(&mut self.config.model, m.clone(), &m)
                                        .changed()
                                    {
                                        self.persist_config();
                                    }
                                }
                            });
                    } else if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.config.model)
                                .desired_width(185.0)
                                .hint_text("Model name..."),
                        )
                        .lost_focus()
                    {
                        self.persist_config();
                    }

                    if !self.models_loading
                        && toolbar_icon_button(
                            ui,
                            ToolbarIcon::Refresh,
                            pal,
                            "Refresh available models",
                        )
                        .clicked()
                    {
                        should_fetch_models = true;
                    }
                    if ui
                        .selectable_label(
                            self.show_composer_settings,
                            RichText::new("URL").size(10.5).monospace(),
                        )
                        .on_hover_text("Endpoint & advanced model options")
                        .clicked()
                    {
                        self.show_composer_settings = !self.show_composer_settings;
                    }
                });

                // Compact status line + contextual quick action (Key / Unload)
                ui.horizontal(|ui| {
                    if let Some(err) = &provider_policy_err {
                        ui.label(
                            RichText::new(format!("! Org policy: {err}"))
                                .size(11.0)
                                .color(pal.red),
                        );
                    } else if !self.models_status.is_empty() {
                        let st_color = if self.models_status.starts_with('●') {
                            pal.green
                        } else if self.models_loading {
                            pal.accent
                        } else {
                            pal.muted
                        };
                        ui.label(RichText::new(&self.models_status).size(11.0).color(st_color));
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.config.provider == "ollama"
                            && !self.config.model.trim().is_empty()
                            && self.models_status.starts_with('●')
                            && ui
                                .small_button("Unload")
                                .on_hover_text("Unload Ollama model from RAM/VRAM immediately")
                                .clicked()
                        {
                            let base = if self.config.base_url.trim().is_empty() {
                                "http://127.0.0.1:11434".to_string()
                            } else {
                                self.config.base_url.trim().to_string()
                            };
                            let model = self.config.model.trim().to_string();
                            self.last_ollama_model = None;
                            self.status_banner =
                                format!("Unloading Ollama model `{model}` from RAM...");
                            self.rt.spawn(async move {
                                let _ = LlmRouter::unload_ollama_model(&base, &model).await;
                            });
                        }
                        if (is_cloud_byok || is_custom_endpoint)
                            && !self.available_models.is_empty()
                            && !self.editing_api_key
                            && ui
                                .small_button("Key")
                                .on_hover_text("Change API key")
                                .clicked()
                        {
                            self.editing_api_key = true;
                        }
                    });
                });

                // Show API Key box only when needed (cloud BYOK without models yet, or editing/settings)
                let show_key_box = ((is_cloud_byok || is_custom_endpoint)
                    && (self.available_models.is_empty() || self.editing_api_key))
                    || self.show_composer_settings;
                if show_key_box {
                    let key_hint = if is_cloud_byok {
                        format!(
                            "Paste {} API key (auto-loads models, stays in memory)...",
                            self.config.provider
                        )
                    } else {
                        "Paste Gemini / OpenAI / Anthropic key to auto-switch & load models..."
                            .to_string()
                    };
                    let key_resp = ui.add(
                        egui::TextEdit::singleline(&mut self.api_key)
                            .password(true)
                            .desired_width(f32::INFINITY)
                            .hint_text(key_hint),
                    );
                    let trimmed_key = self.api_key.trim().to_string();
                    if key_resp.changed() && trimmed_key.len() >= 20 {
                        if let Some(detected) = detect_provider_from_api_key(&trimmed_key) {
                            if detected != self.config.provider
                                && self.check_effective_provider(detected).is_ok()
                            {
                                self.config.provider = detected.to_string();
                                self.available_models.clear();
                                self.persist_config();
                            }
                        }
                        if trimmed_key != self.last_fetched_key {
                            self.last_fetched_key = trimmed_key.clone();
                            should_fetch_models = true;
                        }
                    } else if key_resp.lost_focus()
                        && !trimmed_key.is_empty()
                        && trimmed_key != self.last_fetched_key
                    {
                        self.last_fetched_key = trimmed_key;
                        should_fetch_models = true;
                    }
                }

                // Show custom Base URL only for openai_compatible or when ⚙ is expanded
                if is_custom_endpoint || self.show_composer_settings {
                    let base_resp = ui.add(
                        egui::TextEdit::singleline(&mut self.config.base_url)
                            .desired_width(f32::INFINITY)
                            .hint_text("Custom base URL (e.g. http://127.0.0.1:11434)"),
                    );
                    if base_resp.lost_focus() {
                        self.persist_config();
                        should_fetch_models = true;
                    }
                }

                if should_fetch_models && provider_policy_err.is_none() {
                    self.fetch_provider_models_async(ctx.clone());
                }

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
                    .stick_to_bottom(self.agent_running)
                    .max_height((ui.available_height() - 125.0).max(160.0))
                    .show(ui, |ui| {
                        for (idx, entry) in self.composer_log.iter().enumerate() {
                            match entry {
                                ComposerEntry::User(text) => {
                                    egui::Frame::group(ui.style())
                                        .fill(pal.card)
                                        .inner_margin(8)
                                        .show(ui, |ui| {
                                            ui.label(RichText::new("You").strong().color(ACCENT));
                                            ui.label(text);
                                        });
                                }
                                ComposerEntry::AssistantStream(text) => {
                                    egui::Frame::group(ui.style())
                                        .fill(pal.canvas)
                                        .inner_margin(8)
                                        .show(ui, |ui| {
                                            ui.label(text);
                                        });
                                }
                                ComposerEntry::ToolCall(text)
                                | ComposerEntry::ToolObservation(text) => {
                                    egui::Frame::group(ui.style())
                                        .fill(pal.card)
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
                                        .fill(pal.card)
                                        .inner_margin(8)
                                        .show(ui, |ui| {
                                            ui.label(RichText::new(err).color(RED).monospace());
                                        });
                                }
                                ComposerEntry::Diff { edit, decision } => {
                                    egui::Frame::group(ui.style())
                                        .fill(pal.canvas)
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
                let prompt_hint = format!(
                    "Ask AI Agent... ({}+Enter to send)",
                    self.platform.primary_modifier
                );
                let prompt_resp = ui.add(
                    egui::TextEdit::multiline(&mut self.agent_prompt)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .hint_text(prompt_hint),
                );
                let shortcut_send = prompt_resp.has_focus()
                    && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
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
                        let send_enabled =
                            !self.agent_running && !self.agent_prompt.trim().is_empty();
                        let clicked = ui
                            .add_enabled(send_enabled, egui::Button::new("Run Agent"))
                            .on_hover_text(format!("{}+Enter", self.platform.primary_modifier))
                            .clicked();
                        if send_enabled && (clicked || shortcut_send) {
                            let prompt = std::mem::take(&mut self.agent_prompt).trim().to_string();
                            self.start_agent_turn(prompt, ctx.clone());
                        }
                    });
                });
            });
        }

        // Bottom drawer: Integrated Terminal with explicit height & drag splitter.
        // Using `exact_height` + our own top drag bar guarantees zero upward/downward
        // height drift across repaints or mouse movement.
        if self.show_terminal {
            let max_term_h = (ctx.screen_rect().height() * 0.72).max(180.0);
            self.terminal_height = self.terminal_height.clamp(120.0, max_term_h);

            egui::TopBottomPanel::bottom("terminal_drawer")
                .resizable(false)
                .exact_height(self.terminal_height)
                .frame(
                    egui::Frame::default()
                        .fill(pal.canvas)
                        .inner_margin(egui::Margin {
                            left: 8,
                            right: 8,
                            top: 0,
                            bottom: 8,
                        }),
                )
                .show(ctx, |ui| {
                    // VS Code-style top drag-resize handle
                    let (handle_rect, handle_resp) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 6.0),
                        egui::Sense::drag(),
                    );
                    let active_drag = handle_resp.dragged();
                    if handle_resp.hovered() || active_drag {
                        ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
                    }
                    if active_drag {
                        self.terminal_height = (self.terminal_height - handle_resp.drag_delta().y)
                            .clamp(120.0, max_term_h);
                    }
                    let line_color = if active_drag || handle_resp.hovered() {
                        pal.accent
                    } else {
                        pal.border
                    };
                    let line_thick = if active_drag || handle_resp.hovered() {
                        2.0_f32
                    } else {
                        1.0_f32
                    };
                    ui.painter().line_segment(
                        [
                            egui::pos2(handle_rect.left() - 8.0, handle_rect.top() + 1.0),
                            egui::pos2(handle_rect.right() + 8.0, handle_rect.top() + 1.0),
                        ],
                        egui::Stroke::new(line_thick, line_color),
                    );

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "TERMINAL ({})",
                                self.platform.default_shell
                            ))
                            .strong()
                            .size(11.0)
                            .color(pal.muted),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Hide").clicked() {
                                self.show_terminal = false;
                            }
                            if ui.small_button("Clear").clicked() {
                                self.terminal_output.clear();
                            }
                            if self.terminal_running
                                && ui
                                    .small_button(RichText::new("Stop").color(pal.red).strong())
                                    .clicked()
                            {
                                self.stop_terminal_process();
                            }
                        });
                    });
                    ui.separator();

                    // Pin the input bar at the bottom edge with `Layout::bottom_up` and let the
                    // output ScrollArea fill 100% of the remaining rect (`auto_shrink([false, false])`)
                    // so there is zero per-frame shrink drift and drag-resizing stays rock-solid.
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                        ui.horizontal(|ui| {
                            let prompt_glyph = if self.terminal_running { "›" } else { "$" };
                            let prompt_color = if self.terminal_running {
                                pal.green
                            } else {
                                pal.accent
                            };
                            ui.label(
                                RichText::new(prompt_glyph)
                                    .monospace()
                                    .color(prompt_color),
                            );
                            let hint = if self.terminal_running {
                                "Program is running — type input and press Enter..."
                            } else {
                                "Run shell command (e.g. git status, python test.py)..."
                            };
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.terminal_input)
                                    .desired_width((ui.available_width() - 68.0).max(100.0))
                                    .hint_text(hint),
                            );
                            let btn_label = if self.terminal_running { "Send" } else { "Run" };
                            let submitted = ui.button(btn_label).clicked()
                                || (resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                            if submitted {
                                self.submit_terminal_input(ctx.clone());
                                if self.terminal_running {
                                    resp.request_focus();
                                }
                            }
                        });
                        ui.add_space(4.0);
                        ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("terminal_out_scroll")
                                .auto_shrink([false, false])
                                .stick_to_bottom(self.terminal_running)
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(&self.terminal_output)
                                            .monospace()
                                            .size(12.0)
                                            .color(pal.text),
                                    );
                                });
                        });
                    });
                });
        }

        if self.show_problems {
            let all_diags = self.all_lsp_diagnostics();
            let mut open_diag_path = None;
            let mut trigger_autofix = false;
            egui::TopBottomPanel::bottom("problems_drawer")
                .resizable(true)
                .default_height(175.0)
                .frame(egui::Frame::default().fill(pal.panel).inner_margin(8))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("PROBLEMS ({})", all_diags.len()))
                                .strong()
                                .size(11.0)
                                .color(MUTED),
                        );
                        if !self.lsp_servers_ready.is_empty() {
                            ui.label(
                                RichText::new(format!(
                                    "LSP: {}",
                                    self.lsp_servers_ready.join(", ")
                                ))
                                .monospace()
                                .size(11.0)
                                .color(GREEN),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Close").clicked() {
                                self.show_problems = false;
                            }
                            if ui
                                .add_enabled(
                                    !all_diags.is_empty() && !self.agent_running,
                                    egui::Button::new(
                                        RichText::new("Auto-Fix with Agent")
                                            .color(ACCENT)
                                            .strong(),
                                    ),
                                )
                                .on_hover_text(
                                    "Send active LSP diagnostics to GoDeep Agent to propose unified diffs",
                                )
                                .clicked()
                            {
                                trigger_autofix = true;
                            }
                        });
                    });
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .id_salt("problems_scroll")
                        .show(ui, |ui| {
                            if all_diags.is_empty() {
                                ui.label(
                                    RichText::new(
                                        "No LSP diagnostics. Open or save a Rust, Python, TypeScript, Go, or C/C++ file with a language server installed (rust-analyzer, pyright-langserver, typescript-language-server, gopls, clangd).",
                                    )
                                    .color(MUTED),
                                );
                            }
                            for d in &all_diags {
                                let rel = d
                                    .path
                                    .strip_prefix(&self.root)
                                    .unwrap_or(&d.path)
                                    .to_string_lossy()
                                    .replace('\\', "/");
                                let sev_color = match d.severity {
                                    DiagnosticSeverity::Error => RED,
                                    DiagnosticSeverity::Warning => AMBER,
                                    DiagnosticSeverity::Info => ACCENT,
                                    DiagnosticSeverity::Hint => MUTED,
                                };
                                let label = format!(
                                    "[{}] {}:{}:{}  {}",
                                    d.severity.as_str(),
                                    rel,
                                    d.line,
                                    d.column,
                                    d.message
                                );
                                if ui
                                    .selectable_label(
                                        false,
                                        RichText::new(label)
                                            .monospace()
                                            .size(11.5)
                                            .color(sev_color),
                                    )
                                    .clicked()
                                {
                                    open_diag_path = Some(rel);
                                }
                            }
                        });
                });
            if let Some(p) = open_diag_path {
                self.open_file(&p);
            }
            if trigger_autofix {
                let prompt = format_diagnostics_for_agent(&all_diags, &self.root);
                self.start_agent_turn(prompt, ctx.clone());
            }
        }

        if self.show_debug_drawer {
            let mut open_frame_path = None;
            egui::TopBottomPanel::bottom("debug_drawer")
                .resizable(true)
                .default_height(185.0)
                .frame(egui::Frame::default().fill(pal.panel).inner_margin(8))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("DAP DEBUGGER")
                                .strong()
                                .size(11.0)
                                .color(MUTED),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.dap_program_input)
                                .desired_width(200.0)
                                .hint_text("Target file/binary (default: active tab)"),
                        );
                        let running = self.dap_client.is_some();
                        if ui
                            .add_enabled(
                                !running,
                                egui::Button::new(RichText::new("Start Debug").color(GREEN)),
                            )
                            .clicked()
                        {
                            self.start_dap_session(ctx.clone());
                        }
                        let thread_id = self.dap_stopped_thread.unwrap_or(1);
                        if ui
                            .add_enabled(running, egui::Button::new("Continue"))
                            .clicked()
                        {
                            if let Some(c) = self.dap_client.clone() {
                                self.rt.spawn(async move {
                                    let _ = c.continue_exec(thread_id).await;
                                });
                            }
                        }
                        if ui
                            .add_enabled(running, egui::Button::new("Step Over"))
                            .clicked()
                        {
                            if let Some(c) = self.dap_client.clone() {
                                self.rt.spawn(async move {
                                    let _ = c.step_over(thread_id).await;
                                });
                            }
                        }
                        if ui
                            .add_enabled(running, egui::Button::new("Step In"))
                            .clicked()
                        {
                            if let Some(c) = self.dap_client.clone() {
                                self.rt.spawn(async move {
                                    let _ = c.step_in(thread_id).await;
                                });
                            }
                        }
                        if ui
                            .add_enabled(
                                running,
                                egui::Button::new(RichText::new("Stop").color(RED)),
                            )
                            .clicked()
                        {
                            if let Some(c) = self.dap_client.take() {
                                self.rt.spawn(async move {
                                    let _ = c.disconnect().await;
                                });
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Close").clicked() {
                                self.show_debug_drawer = false;
                            }
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Breakpoint line:").size(11.0).color(MUTED));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.dap_bp_line_input)
                                .desired_width(48.0),
                        );
                        if ui.small_button("+ Breakpoint").clicked() {
                            if let (Some(tab), Ok(line)) = (
                                self.active_tab.and_then(|i| self.tabs.get(i)),
                                self.dap_bp_line_input.trim().parse::<usize>(),
                            ) {
                                let entry = (tab.path.clone(), line.max(1));
                                if !self.dap_breakpoints.contains(&entry) {
                                    self.dap_breakpoints.push(entry);
                                }
                            }
                        }
                        if !self.dap_breakpoints.is_empty()
                            && ui.small_button("Clear BPs").clicked()
                        {
                            self.dap_breakpoints.clear();
                        }
                        for (rel, line) in &self.dap_breakpoints {
                            ui.label(
                                RichText::new(format!("● {rel}:{line}"))
                                    .monospace()
                                    .size(11.0)
                                    .color(RED),
                            );
                        }
                    });
                    ui.separator();
                    ui.columns(2, |cols| {
                        cols[0].label(RichText::new("CALL STACK").size(10.5).color(MUTED));
                        egui::ScrollArea::vertical()
                            .id_salt("dap_frames_scroll")
                            .show(&mut cols[0], |ui| {
                                if self.dap_frames.is_empty() {
                                    ui.label(RichText::new("No active stack frames.").color(MUTED));
                                }
                                for frame in &self.dap_frames {
                                    let loc = frame
                                        .path
                                        .as_deref()
                                        .unwrap_or("<unknown>");
                                    if ui
                                        .selectable_label(
                                            false,
                                            RichText::new(format!(
                                                "{}  ({loc}:{})",
                                                frame.name, frame.line
                                            ))
                                            .monospace()
                                            .size(11.5),
                                        )
                                        .clicked()
                                    {
                                        if let Some(p) = &frame.path {
                                            let rel = Path::new(p)
                                                .strip_prefix(&self.root)
                                                .map(|r| r.to_string_lossy().replace('\\', "/"))
                                                .unwrap_or_else(|_| p.clone());
                                            open_frame_path = Some(rel);
                                        }
                                    }
                                }
                            });

                        cols[1].label(RichText::new("DEBUG CONSOLE").size(10.5).color(MUTED));
                        egui::ScrollArea::vertical()
                            .id_salt("dap_console_scroll")
                            .stick_to_bottom(true)
                            .show(&mut cols[1], |ui| {
                                ui.label(
                                    RichText::new(&self.dap_log)
                                        .monospace()
                                        .size(11.5)
                                        .color(MUTED),
                                );
                            });
                    });
                });
            if let Some(rel) = open_frame_path {
                self.open_file(&rel);
            }
        }

        if self.show_search_drawer {
            egui::TopBottomPanel::bottom("search_drawer")
                .resizable(true)
                .default_height(170.0)
                .frame(egui::Frame::default().fill(pal.panel).inner_margin(8))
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
            .frame(egui::Frame::default().fill(pal.canvas).inner_margin(8))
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
                                has_tab,
                                egui::Button::new(if self.split_tab.is_some() {
                                    "Unsplit"
                                } else {
                                    "Split"
                                }),
                            )
                            .on_hover_text("Toggle side-by-side Split Editor pane")
                            .clicked()
                        {
                            if self.split_tab.is_some() {
                                self.split_tab = None;
                            } else if let Some(active) = self.active_tab {
                                let other = (0..self.tabs.len())
                                    .find(|&i| i != active)
                                    .unwrap_or(active);
                                self.split_tab = Some(other);
                            }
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
                    self.split_tab = match self.split_tab {
                        Some(s) if self.tabs.is_empty() || s == i => None,
                        Some(s) if s > i => Some(s - 1),
                        other => other,
                    };
                    self.persist_config();
                }

                // 3-Way Git Conflict Banner (v0.4)
                if let Some(tab) = self.active_tab.and_then(|i| self.tabs.get(i)) {
                    if has_conflict_markers(&tab.content) {
                        let count = parse_conflict_markers(&tab.content).len();
                        ui.add_space(4.0);
                        egui::Frame::group(ui.style())
                            .fill(pal.card)
                            .inner_margin(6)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "⚠ {count} Git merge conflict(s) detected in {}",
                                            tab.path
                                        ))
                                        .color(AMBER)
                                        .strong(),
                                    );
                                    if ui
                                        .button(
                                            RichText::new("Open 3-Way Merge Resolver")
                                                .color(ACCENT)
                                                .strong(),
                                        )
                                        .clicked()
                                    {
                                        self.show_merge_modal = true;
                                    }
                                });
                            });
                    }
                }

                // Inline Edit Bar (Cmd/Ctrl+I)
                if self.show_inline_bar {
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style())
                        .fill(pal.card)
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

                // Breadcrumbs & In-File Find/Replace Bar (Ctrl/Cmd+F)
                if let Some(idx) = self.active_tab {
                    if let Some(tab) = self.tabs.get(idx) {
                        let crumbs = tab.path.split('/').collect::<Vec<_>>().join("  ›  ");
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(crumbs)
                                    .monospace()
                                    .size(11.0)
                                    .color(pal.muted),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let find_lbl =
                                    format!("Find ({}+F)", self.platform.primary_modifier);
                                if ui
                                    .selectable_label(
                                        self.show_find_bar,
                                        RichText::new(find_lbl).size(11.0).color(pal.muted),
                                    )
                                    .clicked()
                                {
                                    self.show_find_bar = !self.show_find_bar;
                                    if self.show_find_bar {
                                        self.find_focus = true;
                                    }
                                }
                            });
                        });
                    }
                }

                if self.show_find_bar {
                    if let Some(idx) = self.active_tab {
                        if let Some(tab) = self.tabs.get_mut(idx) {
                            let match_count = if self.find_query.is_empty() {
                                0
                            } else {
                                tab.content.matches(&self.find_query).count()
                            };
                            egui::Frame::group(ui.style())
                                .fill(pal.card)
                                .inner_margin(6)
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let find_resp = ui.add(
                                            egui::TextEdit::singleline(&mut self.find_query)
                                                .desired_width(180.0)
                                                .hint_text("Find in file..."),
                                        );
                                        if self.find_focus {
                                            find_resp.request_focus();
                                            self.find_focus = false;
                                        }
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.replace_query)
                                                .desired_width(160.0)
                                                .hint_text("Replace with..."),
                                        );
                                        let count_color = if match_count > 0 {
                                            pal.green
                                        } else {
                                            pal.muted
                                        };
                                        ui.label(
                                            RichText::new(format!("{match_count} match(es)"))
                                                .monospace()
                                                .size(11.0)
                                                .color(count_color),
                                        );
                                        if ui
                                            .add_enabled(
                                                match_count > 0,
                                                egui::Button::new("Replace"),
                                            )
                                            .clicked()
                                        {
                                            tab.content = tab.content.replacen(
                                                &self.find_query,
                                                &self.replace_query,
                                                1,
                                            );
                                        }
                                        if ui
                                            .add_enabled(
                                                match_count > 0,
                                                egui::Button::new("Replace All"),
                                            )
                                            .clicked()
                                        {
                                            tab.content = tab
                                                .content
                                                .replace(&self.find_query, &self.replace_query);
                                        }
                                        if ui.small_button("×").clicked()
                                            || ui.input(|i| i.key_pressed(egui::Key::Escape))
                                        {
                                            self.show_find_bar = false;
                                        }
                                    });
                                });
                            ui.add_space(4.0);
                        }
                    }
                }

                if let Some(idx) = self.active_tab {
                    let split_idx = self.split_tab.filter(|&s| s < self.tabs.len());
                    if let Some(s_idx) = split_idx {
                        let tab_names: Vec<String> = self
                            .tabs
                            .iter()
                            .map(|t| {
                                Path::new(&t.path)
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or(&t.path)
                                    .to_string()
                            })
                            .collect();
                        let mut new_split_idx = s_idx;
                        let mut close_split = false;
                        let mut save_split_idx: Option<usize> = None;

                        ui.columns(2, |cols| {
                            if let Some(tab) = self.tabs.get_mut(idx) {
                                render_code_editor_pane(
                                    &mut cols[0],
                                    tab,
                                    "code_editor_scroll_left",
                                    pal,
                                );
                            }
                            cols[1].horizontal(|ui| {
                                ui.label(
                                    RichText::new("SPLIT")
                                        .strong()
                                        .size(10.5)
                                        .color(pal.accent),
                                );
                                let cur_name = tab_names
                                    .get(new_split_idx)
                                    .cloned()
                                    .unwrap_or_default();
                                egui::ComboBox::from_id_salt("split_tab_select")
                                    .selected_text(cur_name)
                                    .width(170.0)
                                    .show_ui(ui, |ui| {
                                        for (ti, name) in tab_names.iter().enumerate() {
                                            ui.selectable_value(&mut new_split_idx, ti, name);
                                        }
                                    });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("×").clicked() {
                                            close_split = true;
                                        }
                                        if ui.small_button("Save").clicked() {
                                            save_split_idx = Some(new_split_idx);
                                        }
                                    },
                                );
                            });
                            cols[1].separator();
                            if s_idx == idx {
                                cols[1].label(
                                    RichText::new(
                                        "Pick a second open tab from the dropdown above to edit side-by-side.",
                                    )
                                    .size(12.0)
                                    .color(pal.muted),
                                );
                            } else if let Some(tab) = self.tabs.get_mut(s_idx) {
                                render_code_editor_pane(
                                    &mut cols[1],
                                    tab,
                                    "code_editor_scroll_right",
                                    pal,
                                );
                            }
                        });

                        if close_split {
                            self.split_tab = None;
                        } else if new_split_idx != s_idx {
                            self.split_tab = Some(new_split_idx);
                        }
                        if let Some(si) = save_split_idx {
                            if let Some(t) = self.tabs.get(si) {
                                let path = t.path.clone();
                                let content = t.content.clone();
                                if self
                                    .write_file_with_checkpoint(
                                        &path,
                                        &content,
                                        &format!("Saved {path}"),
                                        ctx,
                                    )
                                    .is_ok()
                                {
                                    if let Some(t_mut) = self.tabs.get_mut(si) {
                                        t_mut.saved_content = content;
                                    }
                                }
                            }
                        }
                    } else if let Some(tab) = self.tabs.get_mut(idx) {
                        render_code_editor_pane(ui, tab, "code_editor_scroll", pal);
                    }
                } else {
                    let mut open_recent: Option<PathBuf> = None;
                    ui.vertical_centered(|ui| {
                        ui.add_space(64.0);
                        if let Some(tex) = &self.logo_texture {
                            ui.add(egui::Image::new((tex.id(), egui::vec2(80.0, 80.0))));
                        }
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new("Pure-Rust, GPU-Accelerated AI IDE")
                                .font(semibold_font(13.5))
                                .color(pal.muted),
                        );
                        ui.add_space(22.0);
                        egui::Frame::group(ui.style())
                            .fill(pal.card)
                            .corner_radius(egui::CornerRadius::same(10))
                            .inner_margin(18)
                            .show(ui, |ui| {
                                ui.set_width(400.0);
                                ui.label(
                                    RichText::new("START")
                                        .font(semibold_font(10.5))
                                        .color(pal.muted),
                                );
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    if welcome_action_button(
                                        ui,
                                        WelcomeIcon::OpenFolder,
                                        "Open Folder...",
                                        true,
                                        pal,
                                    )
                                    .clicked()
                                    {
                                        self.browse_workspace_async(ctx.clone());
                                    }
                                    if welcome_action_button(
                                        ui,
                                        WelcomeIcon::NewFile,
                                        "New File",
                                        false,
                                        pal,
                                    )
                                    .clicked()
                                    {
                                        self.show_sidebar = true;
                                        self.sidebar_tab = SidebarTab::Files;
                                        self.create_target = Some(CreateTarget::File);
                                        self.create_input_focus = true;
                                    }
                                    if welcome_action_button(
                                        ui,
                                        WelcomeIcon::CommandPalette,
                                        "Commands",
                                        false,
                                        pal,
                                    )
                                    .clicked()
                                    {
                                        self.show_command_palette = true;
                                        self.command_palette_query.clear();
                                        self.command_palette_focus = true;
                                    }
                                });
                                ui.add_space(12.0);
                                ui.separator();
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new("SHORTCUTS")
                                        .font(semibold_font(10.5))
                                        .color(pal.muted),
                                );
                                ui.add_space(6.0);
                                let m = &self.platform.primary_modifier;
                                for (k, desc) in [
                                    (format!("{m}+P"), "Quick Open file"),
                                    (format!("{m}+Shift+P"), "Command Palette"),
                                    (format!("{m}+F"), "Find & Replace in file"),
                                    (format!("{m}+B"), "Toggle Explorer sidebar"),
                                    (format!("{m}+`"), "Toggle integrated terminal"),
                                    ("F5".to_string(), "Run active file"),
                                ] {
                                    ui.horizontal(|ui| {
                                        let key_badge = egui::Frame::default()
                                            .fill(pal.panel)
                                            .stroke(egui::Stroke::new(1.0_f32, pal.border))
                                            .corner_radius(egui::CornerRadius::same(4))
                                            .inner_margin(egui::Margin::symmetric(6, 2));
                                        ui.allocate_ui(egui::vec2(118.0, 22.0), |ui| {
                                            key_badge.show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(&k)
                                                        .monospace()
                                                        .size(11.0)
                                                        .color(pal.text),
                                                );
                                            });
                                        });
                                        ui.label(
                                            RichText::new(desc).size(12.0).color(pal.muted),
                                        );
                                    });
                                    ui.add_space(2.0);
                                }

                                if !self.config.recent_workspaces.is_empty() {
                                    ui.add_space(10.0);
                                    ui.separator();
                                    ui.label(
                                        RichText::new("RECENT WORKSPACES")
                                            .strong()
                                            .size(11.0)
                                            .color(pal.muted),
                                    );
                                    ui.add_space(4.0);
                                    for recent in &self.config.recent_workspaces {
                                        if ui
                                            .selectable_label(
                                                false,
                                                RichText::new(recent)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(pal.text),
                                            )
                                            .clicked()
                                        {
                                            open_recent = Some(PathBuf::from(recent));
                                        }
                                    }
                                }
                            });
                    });
                    if let Some(path) = open_recent {
                        self.switch_workspace(path, ctx);
                    }
                }
            });

        // Command Palette modal (Cmd/Ctrl+Shift+P)
        if self.show_command_palette {
            let mut close_cp = false;
            let mut run_action: Option<&'static str> = None;
            let commands: &[(&'static str, &'static str)] = &[
                ("open_folder", "Workspace: Open Folder..."),
                ("new_file", "File: New File (Ctrl+N)"),
                ("quick_open", "File: Quick Open (Ctrl+P)"),
                ("find_in_file", "Edit: Find & Replace in Active File (Ctrl+F)"),
                ("toggle_sidebar", "View: Toggle Explorer Sidebar (Ctrl+B)"),
                ("toggle_split", "View: Toggle Split Editor Pane"),
                ("toggle_outline", "View: Toggle Symbol Outline"),
                ("open_marketplace", "Extensions: Open GoDeep Marketplace"),
                ("toggle_agent", "View: Toggle AI Agent Composer"),
                ("toggle_terminal", "View: Toggle Integrated Terminal (Ctrl+`)"),
                ("toggle_debug", "Debug: Toggle DAP Debugger Drawer"),
                ("toggle_problems", "View: Toggle Problems / LSP Diagnostics"),
                ("reindex", "Workspace: Reindex Files & Symbols"),
                ("theme_system", "Theme: System Default (Auto Dark/Light)"),
                ("theme_dark", "Theme: Dark"),
                ("theme_light", "Theme: Light"),
                ("open_mcp", "MCP: Inspect Connected Servers & Tools"),
                ("open_rules", "Rules: View Active Engineering Rules"),
                ("open_settings", "Settings: Open Settings (Ctrl+,)"),
                ("toggle_enterprise", "Settings: Toggle Enterprise Modules (Org / Team / Inbox)"),
                ("open_org", "Enterprise: Open Organization Pack & Seat License"),
                ("open_team", "Enterprise: Open Dormant Team Chat & LiveKit Huddles"),
                ("open_inbox", "Enterprise: Open Actionable Work Inbox"),
            ];
            let q = self.command_palette_query.trim().to_ascii_lowercase();
            let filtered: Vec<(&'static str, &'static str)> = commands
                .iter()
                .copied()
                .filter(|(_, label)| q.is_empty() || label.to_ascii_lowercase().contains(&q))
                .collect();

            let mut modal_open = true;
            egui::Window::new("Command Palette")
                .open(&mut modal_open)
                .anchor(egui::Align2::CENTER_TOP, [0.0, 64.0])
                .collapsible(false)
                .resizable(false)
                .default_width(540.0)
                .show(ctx, |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.command_palette_query)
                            .desired_width(f32::INFINITY)
                            .hint_text("Type a command (theme, terminal, open, MCP...)"),
                    );
                    if self.command_palette_focus {
                        resp.request_focus();
                        self.command_palette_focus = false;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close_cp = true;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        if let Some((id, _)) = filtered.first() {
                            run_action = Some(*id);
                            close_cp = true;
                        }
                    }
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .id_salt("command_palette_scroll")
                        .max_height(320.0)
                        .show(ui, |ui| {
                            for (id, label) in &filtered {
                                if ui
                                    .selectable_label(false, RichText::new(*label).size(12.5))
                                    .clicked()
                                {
                                    run_action = Some(*id);
                                    close_cp = true;
                                }
                            }
                        });
                });
            if !modal_open || close_cp {
                self.show_command_palette = false;
            }
            if let Some(action) = run_action {
                match action {
                    "open_folder" => self.browse_workspace_async(ctx.clone()),
                    "new_file" => {
                        self.show_sidebar = true;
                        self.sidebar_tab = SidebarTab::Files;
                        self.create_target = Some(CreateTarget::File);
                        self.create_input_focus = true;
                    }
                    "quick_open" => {
                        self.show_quick_open = true;
                        self.quick_open_query.clear();
                        self.quick_open_selected = 0;
                        self.quick_open_focus = true;
                    }
                    "find_in_file" => {
                        if self.active_tab.is_some() {
                            self.show_find_bar = true;
                            self.find_focus = true;
                        }
                    }
                    "toggle_sidebar" => self.show_sidebar = !self.show_sidebar,
                    "toggle_split" => {
                        if self.split_tab.is_some() {
                            self.split_tab = None;
                        } else if let Some(active) = self.active_tab {
                            let other = (0..self.tabs.len())
                                .find(|&i| i != active)
                                .unwrap_or(active);
                            self.split_tab = Some(other);
                        }
                    }
                    "toggle_outline" => self.show_outline = !self.show_outline,
                    "open_marketplace" => {
                        self.show_sidebar = true;
                        self.sidebar_tab = SidebarTab::Marketplace;
                    }
                    "toggle_agent" => self.show_agent_panel = !self.show_agent_panel,
                    "toggle_terminal" => self.show_terminal = !self.show_terminal,
                    "toggle_debug" => self.show_debug_drawer = !self.show_debug_drawer,
                    "toggle_problems" => self.show_problems = !self.show_problems,
                    "reindex" => self.reindex_workspace(ctx),
                    "theme_system" => self.set_theme(ThemeId::System, ctx),
                    "theme_dark" => self.set_theme(ThemeId::Dark, ctx),
                    "theme_light" => self.set_theme(ThemeId::Light, ctx),
                    "open_mcp" => self.show_mcp_modal = true,
                    "open_rules" => self.show_rules_modal = true,
                    "open_settings" => self.show_settings_modal = true,
                    "toggle_enterprise" => {
                        self.config.show_enterprise_features =
                            !self.config.show_enterprise_features;
                        self.persist_config();
                    }
                    "open_org" => self.show_org_modal = true,
                    "open_team" => self.show_team_modal = true,
                    "open_inbox" => self.show_inbox_modal = true,
                    _ => {}
                }
            }
        }

        // Fuzzy Quick Open modal (Cmd/Ctrl+P)
        if self.show_quick_open {
            let mut close_modal = false;
            let mut open_selected_path = None;
            let query_snapshot = self.quick_open_query.clone();

            let mut scored_matches: Vec<(i32, String)> = self
                .index
                .as_ref()
                .map(|idx| {
                    idx.list_files()
                        .into_iter()
                        .filter_map(|p| {
                            let s = p.to_string_lossy().replace('\\', "/");
                            if query_snapshot.trim().is_empty() {
                                Some((0, s))
                            } else {
                                fuzzy_match_score(&query_snapshot, &s).map(|score| (score, s))
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            scored_matches
                .sort_by_key(|(score, path)| (std::cmp::Reverse(*score), path.clone()));
            scored_matches.truncate(25);

            if !scored_matches.is_empty() {
                self.quick_open_selected =
                    self.quick_open_selected.min(scored_matches.len() - 1);
            } else {
                self.quick_open_selected = 0;
            }

            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                close_modal = true;
            }
            if !scored_matches.is_empty() {
                if ctx.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                    self.quick_open_selected =
                        (self.quick_open_selected + 1) % scored_matches.len();
                }
                if ctx.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                    self.quick_open_selected = if self.quick_open_selected == 0 {
                        scored_matches.len() - 1
                    } else {
                        self.quick_open_selected - 1
                    };
                }
            }

            let mut modal_open = self.show_quick_open;
            egui::Window::new("Quick Open File")
                .open(&mut modal_open)
                .anchor(egui::Align2::CENTER_TOP, [0.0, 72.0])
                .collapsible(false)
                .resizable(false)
                .default_width(540.0)
                .show(ctx, |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.quick_open_query)
                            .desired_width(f32::INFINITY)
                            .hint_text("Type filename or fuzzy path (↑/↓ + Enter)..."),
                    );
                    if self.quick_open_focus {
                        resp.request_focus();
                        self.quick_open_focus = false;
                    }
                    if resp.changed() {
                        self.quick_open_selected = 0;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        if let Some((_, path)) = scored_matches.get(self.quick_open_selected) {
                            open_selected_path = Some(path.clone());
                            close_modal = true;
                        }
                    }

                    ui.separator();
                    egui::ScrollArea::vertical()
                        .id_salt("quick_open_scroll")
                        .max_height(320.0)
                        .show(ui, |ui| {
                            if scored_matches.is_empty() {
                                ui.label(RichText::new("No matching files.").color(MUTED));
                            }
                            for (idx, (_, path)) in scored_matches.iter().enumerate() {
                                let is_selected = idx == self.quick_open_selected;
                                if ui
                                    .selectable_label(
                                        is_selected,
                                        RichText::new(path).monospace().size(12.5),
                                    )
                                    .clicked()
                                {
                                    open_selected_path = Some(path.clone());
                                    close_modal = true;
                                }
                            }
                        });
                });

            if !modal_open || close_modal {
                self.show_quick_open = false;
            }
            if let Some(p) = open_selected_path {
                self.open_file(&p);
            }
        }

        if self.show_mcp_modal {
            let mut open = self.show_mcp_modal;
            let mut reload_clicked = false;
            let mut create_starter = false;
            egui::Window::new("MCP Host (.mcp.json)")
                .open(&mut open)
                .collapsible(false)
                .default_width(560.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} server(s) · {} tool(s) available to Agent",
                                self.mcp_status.servers.len(),
                                self.mcp_status.tools.len()
                            ))
                            .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Reload .mcp.json").clicked() {
                                reload_clicked = true;
                            }
                            if !self.root.join(".mcp.json").exists()
                                && ui.small_button("Create starter .mcp.json").clicked()
                            {
                                create_starter = true;
                            }
                        });
                    });
                    ui.separator();

                    egui::ScrollArea::vertical()
                        .id_salt("mcp_modal_scroll")
                        .max_height(360.0)
                        .show(ui, |ui| {
                            if self.mcp_status.servers.is_empty() {
                                ui.label(
                                    RichText::new(
                                        "No MCP servers configured. Add a `.mcp.json` file in your workspace root (or `~/.godeep/mcp.json`) using standard `mcpServers` entries.",
                                    )
                                    .color(MUTED),
                                );
                            } else {
                                ui.label(RichText::new("SERVERS").strong().size(11.0).color(MUTED));
                                for srv in &self.mcp_status.servers {
                                    let (state_text, color) = match &srv.state {
                                        McpServerState::Connected { tool_count } => {
                                            (format!("connected ({tool_count} tools)"), GREEN)
                                        }
                                        McpServerState::Configured => ("connecting...".into(), AMBER),
                                        McpServerState::Disabled => ("disabled".into(), MUTED),
                                        McpServerState::Failed(err) => (format!("failed: {err}"), RED),
                                    };
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&srv.name).strong().monospace());
                                        ui.label(
                                            RichText::new(format!("({})", srv.command))
                                                .monospace()
                                                .size(11.0)
                                                .color(MUTED),
                                        );
                                        ui.label(RichText::new(state_text).size(11.5).color(color));
                                    });
                                }
                            }

                            if !self.mcp_status.tools.is_empty() {
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("DISCOVERED TOOLS")
                                        .strong()
                                        .size(11.0)
                                        .color(MUTED),
                                );
                                for tool in &self.mcp_status.tools {
                                    ui.label(
                                        RichText::new(tool.qualified_name())
                                            .monospace()
                                            .size(12.0)
                                            .color(ACCENT),
                                    );
                                    if !tool.description.is_empty() {
                                        ui.label(
                                            RichText::new(&tool.description)
                                                .size(11.5)
                                                .color(MUTED),
                                        );
                                    }
                                }
                            }
                        });
                });
            self.show_mcp_modal = open;
            if create_starter {
                let starter = "{\n  \"mcpServers\": {\n    \"example-disabled\": {\n      \"command\": \"npx\",\n      \"args\": [\"-y\", \"@modelcontextprotocol/server-everything\"],\n      \"disabled\": true\n    }\n  }\n}\n";
                if fs::write(self.root.join(".mcp.json"), starter).is_ok() {
                    self.open_file(".mcp.json");
                    self.reindex_workspace(ctx);
                    self.reload_mcp_async(ctx.clone());
                }
            } else if reload_clicked {
                self.reload_mcp_async(ctx.clone());
            }
        }

        if self.show_merge_modal {
            let mut open = self.show_merge_modal;
            let mut pending_resolve: Option<(Option<usize>, MergeChoice)> = None;
            let mut save_after = false;

            if let Some(tab) = self.active_tab.and_then(|i| self.tabs.get(i)) {
                let hunks = parse_conflict_markers(&tab.content);
                let tab_path = tab.path.clone();
                egui::Window::new(format!("3-Way Merge Resolver — {tab_path}"))
                    .open(&mut open)
                    .collapsible(false)
                    .default_width(780.0)
                    .show(ctx, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{} remaining conflict(s)", hunks.len()))
                                    .color(if hunks.is_empty() { GREEN } else { AMBER })
                                    .strong(),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .small_button(RichText::new("Save Resolved").color(GREEN))
                                    .clicked()
                                {
                                    save_after = true;
                                }
                                if !hunks.is_empty() {
                                    if ui.small_button("Accept All Both").clicked() {
                                        pending_resolve = Some((None, MergeChoice::AcceptBoth));
                                    }
                                    if ui.small_button("Accept All Incoming").clicked() {
                                        pending_resolve = Some((None, MergeChoice::AcceptTheirs));
                                    }
                                    if ui.small_button("Accept All Current").clicked() {
                                        pending_resolve = Some((None, MergeChoice::AcceptOurs));
                                    }
                                }
                            });
                        });
                        ui.separator();
                        egui::ScrollArea::vertical()
                            .id_salt("merge_resolver_scroll")
                            .max_height(460.0)
                            .show(ui, |ui| {
                                if hunks.is_empty() {
                                    ui.label(
                                        RichText::new(
                                            "All merge conflicts resolved! Click Save Resolved to write to disk.",
                                        )
                                        .color(GREEN),
                                    );
                                }
                                for hunk in &hunks {
                                    egui::Frame::group(ui.style())
                                        .fill(pal.card)
                                        .inner_margin(6)
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "Conflict #{} (lines {}-{})",
                                                        hunk.index + 1,
                                                        hunk.start_line,
                                                        hunk.end_line
                                                    ))
                                                    .strong()
                                                    .color(AMBER),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        if ui.small_button("Accept Both").clicked() {
                                                            pending_resolve = Some((
                                                                Some(hunk.index),
                                                                MergeChoice::AcceptBoth,
                                                            ));
                                                        }
                                                        if ui
                                                            .small_button(
                                                                RichText::new("Accept Incoming")
                                                                    .color(ACCENT),
                                                            )
                                                            .clicked()
                                                        {
                                                            pending_resolve = Some((
                                                                Some(hunk.index),
                                                                MergeChoice::AcceptTheirs,
                                                            ));
                                                        }
                                                        if ui
                                                            .small_button(
                                                                RichText::new("Accept Current")
                                                                    .color(GREEN),
                                                            )
                                                            .clicked()
                                                        {
                                                            pending_resolve = Some((
                                                                Some(hunk.index),
                                                                MergeChoice::AcceptOurs,
                                                            ));
                                                        }
                                                    },
                                                );
                                            });
                                            ui.columns(2, |cols| {
                                                cols[0].label(
                                                    RichText::new(format!(
                                                        "CURRENT ({})",
                                                        hunk.ours_label
                                                    ))
                                                    .size(10.5)
                                                    .color(GREEN),
                                                );
                                                cols[0].label(
                                                    RichText::new(&hunk.ours)
                                                        .monospace()
                                                        .size(11.5),
                                                );
                                                cols[1].label(
                                                    RichText::new(format!(
                                                        "INCOMING ({})",
                                                        hunk.theirs_label
                                                    ))
                                                    .size(10.5)
                                                    .color(ACCENT),
                                                );
                                                cols[1].label(
                                                    RichText::new(&hunk.theirs)
                                                        .monospace()
                                                        .size(11.5),
                                                );
                                            });
                                        });
                                    ui.add_space(4.0);
                                }
                            });
                    });
            } else {
                open = false;
            }
            self.show_merge_modal = open;

            if let Some((hunk_opt, choice)) = pending_resolve {
                if let Some(tab) = self.active_tab.and_then(|i| self.tabs.get_mut(i)) {
                    let updated = match hunk_opt {
                        Some(idx) => resolve_conflict(&tab.content, idx, choice),
                        None => Some(resolve_all_conflicts(&tab.content, choice)),
                    };
                    if let Some(new_text) = updated {
                        tab.content = new_text;
                    }
                }
            }
            if save_after {
                self.save_active_tab(ctx);
                self.show_merge_modal = false;
            }
        }

        if self.show_org_modal {
            let mut open = self.show_org_modal;
            let mut create_starter = false;
            let mut reload_org = false;
            let mut build_oidc = false;
            egui::Window::new("Organization Pack & Seat Licensing (v0.5)")
                .open(&mut open)
                .collapsible(false)
                .default_width(580.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(self.org_pack.summary_label())
                                .strong()
                                .color(if self.org_pack.policy.is_some() { GREEN } else { MUTED }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Reload").clicked() {
                                reload_org = true;
                            }
                            if self.org_pack.policy.is_none()
                                && ui.small_button("Create starter org-pack.toml").clicked()
                            {
                                create_starter = true;
                            }
                        });
                    });
                    ui.separator();

                    if let Some(policy) = &self.org_pack.policy {
                        ui.label(
                            RichText::new(format!(
                                "Org ID: {} · Telemetry: {}",
                                policy.org_id,
                                if policy.allow_telemetry { "allowed" } else { "disabled" }
                            ))
                            .monospace()
                            .size(11.5),
                        );
                        let provs = if policy.allowed_providers.is_empty() {
                            "all".to_string()
                        } else {
                            policy.allowed_providers.join(", ")
                        };
                        ui.label(
                            RichText::new(format!("Allowed LLM providers: {provs}"))
                                .monospace()
                                .size(11.5)
                                .color(ACCENT),
                        );
                        if !policy.allowed_email_domains.is_empty() {
                            ui.label(
                                RichText::new(format!(
                                    "Allowed work email domains: {}",
                                    policy.allowed_email_domains.join(", ")
                                ))
                                .size(11.5)
                                .color(MUTED),
                            );
                        }
                        if policy.oidc_issuer.is_some() {
                            ui.add_space(6.0);
                            if ui.small_button("Generate Work Email OIDC Login URL").clicked() {
                                build_oidc = true;
                            }
                        }
                        if let Some(url) = &self.oidc_preview_url {
                            ui.label(RichText::new(url).monospace().size(10.5).color(ACCENT));
                        }
                    } else {
                        ui.label(
                            RichText::new(
                                "Running in Personal mode (no org-pack.toml found). Teams can drop an `org-pack.toml` in the workspace or `~/.godeep/` to enforce LLM provider allowlists, work-email OIDC SSO, and offline seat licenses.",
                            )
                            .color(MUTED),
                        );
                    }

                    ui.add_space(8.0);
                    ui.separator();
                    match &self.org_pack.license {
                        Some(lic) => {
                            let valid_lbl = if self.org_pack.is_license_unexpired() {
                                ("Active", GREEN)
                            } else {
                                ("Expired", RED)
                            };
                            ui.label(
                                RichText::new(format!(
                                    "Seat License [{}]: {} ({}, tier={})",
                                    valid_lbl.0, lic.subject_email, lic.org_id, lic.tier
                                ))
                                .monospace()
                                .size(11.5)
                                .color(valid_lbl.1),
                            );
                        }
                        None => {
                            ui.label(
                                RichText::new("No `.godeep/seat-license.json` installed.")
                                    .size(11.5)
                                    .color(MUTED),
                            );
                        }
                    }
                });
            self.show_org_modal = open;
            if create_starter {
                let target = self.root.join("org-pack.toml");
                if fs::write(&target, STARTER_ORG_PACK_TOML).is_ok() {
                    self.org_pack = OrgPackState::load(&self.root);
                    self.open_file("org-pack.toml");
                    self.reindex_workspace(ctx);
                }
            } else if reload_org {
                self.org_pack = OrgPackState::load(&self.root);
                self.oidc_preview_url = None;
            } else if build_oidc {
                if let Some(policy) = &self.org_pack.policy {
                    match build_oidc_login_request(
                        policy,
                        "http://127.0.0.1:41920/callback",
                        &self.root.display().to_string(),
                    ) {
                        Ok(req) => self.oidc_preview_url = Some(req.authorize_url),
                        Err(err) => self.status_banner = format!("OIDC config error: {err}"),
                    }
                }
            }
        }

        if self.show_team_modal {
            let mut open = self.show_team_modal;
            egui::Window::new("Team Chat & Live Huddles (v0.6 — Dormant Until Invoked)")
                .open(&mut open)
                .collapsible(false)
                .default_width(620.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if self.comms.is_dormant() {
                            ui.label(
                                RichText::new("Status: DORMANT (0 background sockets / 0 MB idle)")
                                    .color(MUTED),
                            );
                            if ui
                                .button(RichText::new("Wake Team Suite").color(GREEN).strong())
                                .clicked()
                            {
                                self.comms.activate(&self.root);
                                if let Some(first) = self.comms.channels().first() {
                                    self.active_channel = first.0.clone();
                                }
                            }
                        } else {
                            ui.label(RichText::new("Status: ACTIVE").color(GREEN).strong());
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .small_button(RichText::new("Sleep (Dormant)").color(AMBER))
                                    .clicked()
                                {
                                    self.comms.deactivate();
                                }
                            });
                        }
                    });

                    if !self.comms.is_dormant() {
                        ui.separator();
                        // LiveKit Huddle bar
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Huddle:").strong().color(ACCENT));
                            if let Some(huddle) = self.comms.active_huddle().cloned() {
                                ui.label(
                                    RichText::new(format!(
                                        "Live in `{}` ({} participant) · {}",
                                        huddle.room_name,
                                        huddle.participants.len(),
                                        huddle.join_url()
                                    ))
                                    .monospace()
                                    .size(11.0)
                                    .color(GREEN),
                                );
                                if ui
                                    .small_button(RichText::new("Leave Huddle").color(RED))
                                    .clicked()
                                {
                                    self.comms.leave_huddle();
                                }
                            } else {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.huddle_room_input)
                                        .desired_width(180.0)
                                        .hint_text("Huddle room name..."),
                                );
                                if ui
                                    .small_button(RichText::new("Start LiveKit Huddle").color(GREEN))
                                    .clicked()
                                {
                                    let room = self.huddle_room_input.trim().to_string();
                                    if !room.is_empty() {
                                        let _ = self.comms.start_huddle(&room, "me");
                                    }
                                }
                            }
                        });
                        ui.separator();

                        // Channel selector
                        let channels: Vec<String> =
                            self.comms.channels().iter().map(|c| c.0.clone()).collect();
                        ui.horizontal_wrapped(|ui| {
                            for ch in &channels {
                                ui.selectable_value(&mut self.active_channel, ch.clone(), ch);
                            }
                        });

                        let chan_id = ChannelId(self.active_channel.clone());
                        egui::ScrollArea::vertical()
                            .id_salt("team_chat_scroll")
                            .max_height(240.0)
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                let msgs = self.comms.messages_for(&chan_id);
                                if msgs.is_empty() {
                                    ui.label(
                                        RichText::new(
                                            "No messages yet. Configure `.godeep/comms.json` with a Matrix homeserver & token for live sync, or post locally here.",
                                        )
                                        .color(MUTED),
                                    );
                                }
                                for m in msgs {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(format!("{}:", m.sender))
                                                .strong()
                                                .color(ACCENT),
                                        );
                                        ui.label(&m.body);
                                    });
                                }
                            });

                        ui.horizontal(|ui| {
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.team_message_input)
                                    .desired_width(ui.available_width() - 75.0)
                                    .hint_text(format!("Message {}...", self.active_channel)),
                            );
                            if ui.button("Send").clicked()
                                || (resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                            {
                                let body = std::mem::take(&mut self.team_message_input);
                                if !body.trim().is_empty() {
                                    let _ = self.comms.post_local_message(&chan_id, "me", &body);
                                    if let Some(cfg) =
                                        self.comms.config().filter(|c| c.has_matrix()).cloned()
                                    {
                                        let room = chan_id.0.clone();
                                        self.rt.spawn(async move {
                                            let client = MatrixRestClient::new(
                                                cfg.matrix_homeserver,
                                                cfg.matrix_access_token,
                                            );
                                            let _ = client.send_text(&room, &body).await;
                                        });
                                    }
                                }
                            }
                        });
                    }
                });
            self.show_team_modal = open;
        }

        if self.show_inbox_modal {
            let mut open = self.show_inbox_modal;
            let mut agent_prompt_to_run: Option<String> = None;
            let mut toggle_resolve: Option<(String, bool)> = None;
            let mut open_rel_path: Option<String> = None;
            let mut seed_samples = false;
            let mut add_manual_item = false;

            egui::Window::new("Actionable Work Inbox (v0.7)")
                .open(&mut open)
                .collapsible(false)
                .default_width(640.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} unresolved ({} urgent)",
                                self.work_inbox.unresolved_count(),
                                self.work_inbox.urgent_unresolved_count()
                            ))
                            .strong()
                            .color(if self.work_inbox.urgent_unresolved_count() > 0 {
                                RED
                            } else {
                                MUTED
                            }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if self.work_inbox.items().is_empty()
                                && ui.small_button("Load Sample Items").clicked()
                            {
                                seed_samples = true;
                            }
                        });
                    });
                    ui.separator();

                    // Quick add actionable item
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.inbox_new_subject)
                                .desired_width(220.0)
                                .hint_text("Subject (e.g. CI failed on macOS)..."),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.inbox_new_details)
                                .desired_width(250.0)
                                .hint_text("Details / error snippet..."),
                        );
                        if ui.small_button("+ Add").clicked()
                            && !self.inbox_new_subject.trim().is_empty()
                        {
                            add_manual_item = true;
                        }
                    });
                    ui.separator();

                    egui::ScrollArea::vertical()
                        .id_salt("work_inbox_scroll")
                        .max_height(360.0)
                        .show(ui, |ui| {
                            if self.work_inbox.items().is_empty() {
                                ui.label(
                                    RichText::new(
                                        "Work Inbox is clear. Drop items into `.godeep/inbox.json`, add one above, or click Load Sample Items.",
                                    )
                                    .color(MUTED),
                                );
                            }
                            for item in self.work_inbox.items() {
                                let p_color = if item.resolved {
                                    MUTED
                                } else {
                                    match item.priority {
                                        InboxPriority::Urgent => RED,
                                        InboxPriority::High => AMBER,
                                        InboxPriority::Normal => ACCENT,
                                    }
                                };
                                egui::Frame::group(ui.style())
                                    .fill(pal.card)
                                    .inner_margin(6)
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "[{} · {}]",
                                                    item.priority.as_str(),
                                                    item.category.as_str()
                                                ))
                                                .monospace()
                                                .size(10.5)
                                                .color(p_color)
                                                .strong(),
                                            );
                                            ui.label(
                                                RichText::new(&item.subject)
                                                    .strong()
                                                    .color(if item.resolved {
                                                        MUTED
                                                    } else {
                                                        Color32::WHITE
                                                    }),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    let done_lbl = if item.resolved {
                                                        "Reopen"
                                                    } else {
                                                        "Mark Done"
                                                    };
                                                    if ui.small_button(done_lbl).clicked() {
                                                        toggle_resolve =
                                                            Some((item.id.clone(), !item.resolved));
                                                    }
                                                    if !item.resolved
                                                        && ui
                                                            .add_enabled(
                                                                !self.agent_running,
                                                                egui::Button::new(
                                                                    RichText::new("Fix in Agent")
                                                                        .color(ACCENT)
                                                                        .strong(),
                                                                )
                                                                .small(),
                                                            )
                                                            .clicked()
                                                    {
                                                        agent_prompt_to_run = Some(
                                                            format_inbox_item_for_agent(item),
                                                        );
                                                    }
                                                },
                                            );
                                        });
                                        if !item.body_preview.is_empty() {
                                            ui.label(
                                                RichText::new(&item.body_preview)
                                                    .size(11.5)
                                                    .color(MUTED),
                                            );
                                        }
                                        if let Some(path) = &item.related_path {
                                            if ui
                                                .small_button(
                                                    RichText::new(format!("Open {path}"))
                                                        .monospace()
                                                        .size(10.5)
                                                        .color(ACCENT),
                                                )
                                                .clicked()
                                            {
                                                open_rel_path = Some(path.clone());
                                            }
                                        }
                                    });
                                ui.add_space(4.0);
                            }
                        });
                });

            self.show_inbox_modal = open;
            if seed_samples {
                self.work_inbox.seed_samples();
                let _ = self.work_inbox.save(&self.root);
            }
            if add_manual_item {
                let subject = std::mem::take(&mut self.inbox_new_subject);
                let details = std::mem::take(&mut self.inbox_new_details);
                let priority = triage_priority(&subject, &details);
                let related_path = self
                    .active_tab
                    .and_then(|i| self.tabs.get(i))
                    .map(|t| t.path.clone());
                self.work_inbox.add_item(WorkInboxItem {
                    id: String::new(),
                    sender: "workspace@local".into(),
                    subject,
                    body_preview: details,
                    category: InboxCategory::WorkEmail,
                    priority,
                    related_path,
                    resolved: false,
                });
                let _ = self.work_inbox.save(&self.root);
            }
            if let Some((id, resolved)) = toggle_resolve {
                self.work_inbox.mark_resolved(&id, resolved);
                let _ = self.work_inbox.save(&self.root);
            }
            if let Some(path) = open_rel_path {
                self.open_file(&path);
            }
            if let Some(prompt) = agent_prompt_to_run {
                self.show_inbox_modal = false;
                self.start_agent_turn(prompt, ctx.clone());
            }
        }

        // Dedicated Settings modal (opened from bottom-left Activity Bar gear or Ctrl+,)
        if self.show_settings_modal {
            let mut open = true;
            let mut toggle_public_apis_setting: Option<bool> = None;
            egui::Window::new("Settings")
                .open(&mut open)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .collapsible(false)
                .resizable(false)
                .default_width(440.0)
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new("APPEARANCE")
                            .font(semibold_font(11.0))
                            .color(pal.muted),
                    );
                    ui.add_space(4.0);
                    let mut selected_theme = self.theme;
                    egui::ComboBox::from_id_salt("settings_modal_theme_select")
                        .selected_text(selected_theme.label())
                        .width(220.0)
                        .show_ui(ui, |ui| {
                            for &t in ThemeId::ALL {
                                ui.selectable_value(&mut selected_theme, t, t.label());
                            }
                        });
                    if selected_theme != self.theme {
                        self.set_theme(selected_theme, ctx);
                    }

                    ui.add_space(10.0);
                    ui.separator();
                    ui.label(
                        RichText::new("PLUGINS & INTEGRATIONS")
                            .font(semibold_font(11.0))
                            .color(pal.muted),
                    );
                    ui.add_space(4.0);
                    let mut pub_apis = self.config.public_apis_enabled;
                    if ui
                        .checkbox(
                            &mut pub_apis,
                            "Public APIs Hub (1,400+ APIs + live probe_api Agent tools)",
                        )
                        .on_hover_text("0 prompt tokens when disabled")
                        .changed()
                    {
                        toggle_public_apis_setting = Some(pub_apis);
                    }

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let mcp_count = self.mcp_status.tools.len();
                        if ui
                            .button(format!("MCP Servers ({mcp_count})"))
                            .clicked()
                        {
                            self.show_mcp_modal = true;
                        }
                        if ui.button("Engineering Rules").clicked() {
                            self.show_rules_modal = true;
                        }
                        if ui.button("Reindex Workspace").clicked() {
                            self.reindex_workspace(ctx);
                        }
                    });

                    ui.add_space(10.0);
                    ui.separator();
                    ui.label(
                        RichText::new("ENTERPRISE / TEAM MODULES")
                            .font(semibold_font(11.0))
                            .color(pal.muted),
                    );
                    ui.add_space(4.0);
                    if ui
                        .checkbox(
                            &mut self.config.show_enterprise_features,
                            "Show Org Pack, Team Chat & Work Inbox in top bar",
                        )
                        .changed()
                    {
                        self.persist_config();
                    }
                    if self.config.show_enterprise_features {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui.small_button("Org Pack").clicked() {
                                self.show_org_modal = true;
                            }
                            if ui.small_button("Team Chat").clicked() {
                                self.show_team_modal = true;
                            }
                            if ui.small_button("Work Inbox").clicked() {
                                self.show_inbox_modal = true;
                            }
                        });
                    }
                });
            if !open {
                self.show_settings_modal = false;
            }
            if let Some(enable) = toggle_public_apis_setting {
                self.config.public_apis_enabled = enable;
                self.persist_config();
                if enable {
                    self.public_apis_catalog =
                        Some(PublicApisCatalog::load_or_starter(&self.root));
                    self.sync_public_apis_async(ctx.clone());
                } else {
                    self.public_apis_catalog = None;
                    self.public_apis_probe_output = None;
                    self.public_apis_status.clear();
                }
            }
        }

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

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Terminate any active terminal command, debugger, MCP servers, and dormant comms.
        self.stop_terminal_process();
        self.dap_client = None;
        self.mcp_registry.shutdown_all();
        self.comms.deactivate();

        let lsp = Arc::clone(&self.lsp);
        let ollama_to_unload = self.last_ollama_model.take();
        self.rt.block_on(async move {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(1500), async {
                lsp.shutdown_all().await;
                if let Some((base, model)) = ollama_to_unload {
                    let _ = LlmRouter::unload_ollama_model(&base, &model).await;
                }
            })
            .await;
        });
    }
}

fn spawn_lsp_manager(
    rt: &Arc<Runtime>,
    tx: &mpsc::UnboundedSender<UiMessage>,
    ctx: egui::Context,
    root: PathBuf,
) -> Arc<LspManager> {
    let (lsp_tx, mut lsp_rx) = mpsc::unbounded_channel::<LspEvent>();
    let ui_tx = tx.clone();
    rt.spawn(async move {
        while let Some(ev) = lsp_rx.recv().await {
            let _ = ui_tx.send(UiMessage::Lsp(ev));
            ctx.request_repaint();
        }
    });
    Arc::new(LspManager::new(root, Some(lsp_tx)))
}

fn format_line_numbers(line_count: usize) -> String {
    let count = line_count.max(1);
    let width = count.to_string().len().max(2);
    let mut out = String::with_capacity(count * (width + 1));
    for n in 1..=count {
        if n > 1 {
            out.push('\n');
        }
        let _ = write!(out, "{n:>width$}");
    }
    out
}

fn fuzzy_match_score(query: &str, candidate: &str) -> Option<i32> {
    let q: Vec<char> = query
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if q.is_empty() {
        return Some(0);
    }
    let cand_lower = candidate.to_ascii_lowercase();
    let cand_chars: Vec<char> = cand_lower.chars().collect();
    let basename_start = cand_chars
        .iter()
        .rposition(|&c| c == '/')
        .map_or(0, |pos| pos + 1);

    let mut qi = 0usize;
    let mut score = 0i32;
    let mut prev_match: Option<usize> = None;

    for (ci, &ch) in cand_chars.iter().enumerate() {
        if qi < q.len() && ch == q[qi] {
            score += 10;
            if prev_match.is_some_and(|p| p + 1 == ci) {
                score += 12;
            }
            if ci == 0 || matches!(cand_chars[ci - 1], '/' | '_' | '-' | '.') {
                score += 15;
            }
            if ci >= basename_start {
                score += 10;
            }
            prev_match = Some(ci);
            qi += 1;
        }
    }

    if qi != q.len() {
        return None;
    }

    let q_str: String = q.into_iter().collect();
    if cand_lower.contains(&q_str) {
        score += 30;
    }
    Some(score - (cand_chars.len() as i32))
}

/// Prevent Windows from popping up an external `System32` console window for child processes.
fn configure_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

fn display_language_for_path(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "Rust",
        "py" => "Python",
        "ts" | "tsx" => "TypeScript",
        "js" | "jsx" => "JavaScript",
        "go" => "Go",
        "c" | "h" => "C",
        "cpp" | "cc" | "hpp" => "C++",
        "toml" => "TOML",
        "json" => "JSON",
        "yaml" | "yml" => "YAML",
        "md" => "Markdown",
        "sh" | "ps1" => "Shell",
        _ => "Plain Text",
    }
}

fn hash_str(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Evaluate organization provider policy only when Enterprise mode is enabled.
/// In default open-source mode (`enterprise_enabled == false`), org policies stay dormant.
fn check_provider_policy(
    org_pack: &OrgPackState,
    enterprise_enabled: bool,
    provider: &str,
) -> Result<(), OrgPackError> {
    if !enterprise_enabled {
        return Ok(());
    }
    org_pack.check_provider(provider)
}

fn build_cached_explorer_data(index: Option<&WorkspaceIndex>) -> (Vec<String>, FileTreeNode) {
    let files: Vec<String> = index
        .map(|idx| {
            idx.list_files()
                .into_iter()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .collect()
        })
        .unwrap_or_default();
    let visible = &files[..files.len().min(400)];
    let tree = build_file_tree(visible);
    (files, tree)
}

fn render_code_editor_pane(
    ui: &mut egui::Ui,
    tab: &mut EditorTab,
    scroll_id: &str,
    pal: ThemePalette,
) {
    let ext = Path::new(&tab.path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_string();
    let is_dark = pal.is_dark;
    let min_rows = ((ui.available_height() / 18.0) as usize).max(20);

    let content_hash = hash_str(&tab.content);
    let (line_count, gutter_text) = tab.gutter_cache.ensure(&tab.content, content_hash);
    let gutter_width = ((line_count.to_string().len().max(2) as f32) * 8.0) + 12.0;

    let content = &mut tab.content;
    let layout_cache = &mut tab.layout_cache;
    let mut layouter = |ui: &egui::Ui, text: &str, _wrap_width: f32| {
        let text_hash = hash_str(text);
        let ppp_bits = ui.ctx().pixels_per_point().to_bits();
        if let Some(galley) = layout_cache.get(text.len(), text_hash, is_dark, ppp_bits) {
            return galley;
        }
        let mut job = crate::syntax::highlight_to_layout_job_themed(text, &ext, is_dark);
        job.wrap.max_width = f32::INFINITY;
        let galley = ui.fonts(|f| f.layout_job(job));
        layout_cache.store(
            text.len(),
            text_hash,
            is_dark,
            ppp_bits,
            Arc::clone(&galley),
        );
        galley
    };

    egui::ScrollArea::both().id_salt(scroll_id).show(ui, |ui| {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.add_space(2.0);
                ui.add_sized(
                    [gutter_width, 0.0],
                    egui::Label::new(
                        RichText::new(gutter_text)
                            .monospace()
                            .size(13.0)
                            .color(pal.muted),
                    )
                    .selectable(false),
                );
            });
            ui.add(
                egui::TextEdit::multiline(content)
                    .code_editor()
                    .desired_width(f32::INFINITY)
                    .desired_rows(min_rows)
                    .layouter(&mut layouter),
            );
        });
    });
}

#[derive(Default)]
struct FileTreeNode {
    dirs: BTreeMap<String, FileTreeNode>,
    files: Vec<(String, String)>, // (display_name, full_rel_path)
}

fn build_file_tree(paths: &[String]) -> FileTreeNode {
    let mut root = FileTreeNode::default();
    for rel in paths {
        let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut node = &mut root;
        for dir in &parts[..parts.len() - 1] {
            node = node.dirs.entry((*dir).to_string()).or_default();
        }
        let name = (*parts.last().unwrap_or(&"")).to_string();
        node.files.push((name, rel.clone()));
    }
    root
}

fn collect_all_dir_keys(paths: &[String]) -> Vec<String> {
    let mut dirs = BTreeSet::new();
    for rel in paths {
        let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        if parts.len() <= 1 {
            continue;
        }
        let mut acc = String::new();
        for seg in &parts[..parts.len() - 1] {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            dirs.insert(acc.clone());
        }
    }
    dirs.into_iter().collect()
}

fn file_accent_color(name: &str, pal: ThemePalette) -> Color32 {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Color32::from_rgb(249, 115, 22),
        "py" => Color32::from_rgb(56, 189, 248),
        "ts" | "tsx" => Color32::from_rgb(59, 130, 246),
        "js" | "jsx" | "mjs" | "cjs" => pal.amber,
        "go" => Color32::from_rgb(34, 211, 238),
        "toml" | "yaml" | "yml" => pal.green,
        "json" => pal.amber,
        "css" | "scss" | "html" => Color32::from_rgb(192, 132, 252),
        "md" => Color32::from_rgb(148, 163, 184),
        _ => pal.muted,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_file_tree(
    ui: &mut egui::Ui,
    node: &FileTreeNode,
    prefix: &str,
    depth: usize,
    active_path: Option<&str>,
    expanded_dirs: &mut BTreeSet<String>,
    selected_dir: &mut Option<String>,
    pal: ThemePalette,
    clicked_path: &mut Option<String>,
    context_pin: &mut Option<String>,
    context_rename: &mut Option<String>,
    context_delete: &mut Option<String>,
    context_new_in_dir: &mut Option<(CreateTarget, String)>,
) {
    let indent_step = 14.0_f32;
    let row_height = 22.0_f32;
    let indent = (depth as f32) * indent_step;

    for (dir_name, child) in &node.dirs {
        let dir_key = if prefix.is_empty() {
            dir_name.clone()
        } else {
            format!("{prefix}/{dir_name}")
        };
        let is_expanded = expanded_dirs.contains(&dir_key);
        let is_selected = selected_dir.as_deref() == Some(dir_key.as_str());

        let (rect, resp) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), row_height),
            egui::Sense::click(),
        );
        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            if is_selected {
                let bg = Color32::from_rgba_unmultiplied(
                    pal.accent.r(),
                    pal.accent.g(),
                    pal.accent.b(),
                    28,
                );
                painter.rect_filled(rect, egui::CornerRadius::same(4), bg);
            } else if resp.hovered() {
                let bg = Color32::from_rgba_unmultiplied(
                    pal.text.r(),
                    pal.text.g(),
                    pal.text.b(),
                    14,
                );
                painter.rect_filled(rect, egui::CornerRadius::same(4), bg);
            }

            // Subtle vertical indent guide lines
            for lvl in 0..depth {
                let gx = rect.left() + 8.0 + (lvl as f32) * indent_step;
                painter.line_segment(
                    [egui::pos2(gx, rect.top()), egui::pos2(gx, rect.bottom())],
                    egui::Stroke::new(1.0_f32, pal.border),
                );
            }

            let chev_rect = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 8.0 + indent, rect.center().y),
                egui::vec2(10.0, 10.0),
            );
            paint_chevron(painter, chev_rect, is_expanded, pal.muted);

            let folder_rect = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 23.0 + indent, rect.center().y),
                egui::vec2(14.0, 14.0),
            );
            let folder_color = if is_expanded || is_selected {
                pal.accent
            } else {
                pal.muted
            };
            paint_folder_glyph(painter, folder_rect, is_expanded, folder_color);

            painter.text(
                egui::pos2(rect.left() + 34.0 + indent, rect.center().y),
                egui::Align2::LEFT_CENTER,
                dir_name,
                egui::FontId::proportional(12.5),
                pal.text,
            );
        }

        if resp.clicked() {
            *selected_dir = Some(dir_key.clone());
            if is_expanded {
                expanded_dirs.remove(&dir_key);
            } else {
                expanded_dirs.insert(dir_key.clone());
            }
        }
        resp.context_menu(|ui| {
            if ui
                .button(if is_expanded { "Collapse" } else { "Expand" })
                .clicked()
            {
                *selected_dir = Some(dir_key.clone());
                if is_expanded {
                    expanded_dirs.remove(&dir_key);
                } else {
                    expanded_dirs.insert(dir_key.clone());
                }
                ui.close_menu();
            }
            ui.separator();
            if ui.button("New File Here...").clicked() {
                *context_new_in_dir = Some((CreateTarget::File, dir_key.clone()));
                ui.close_menu();
            }
            if ui.button("New Folder Here...").clicked() {
                *context_new_in_dir = Some((CreateTarget::Folder, dir_key.clone()));
                ui.close_menu();
            }
        });

        if is_expanded {
            render_file_tree(
                ui,
                child,
                &dir_key,
                depth + 1,
                active_path,
                expanded_dirs,
                selected_dir,
                pal,
                clicked_path,
                context_pin,
                context_rename,
                context_delete,
                context_new_in_dir,
            );
        }
    }

    for (file_name, full_path) in &node.files {
        let selected = active_path == Some(full_path.as_str());
        let accent = file_accent_color(file_name, pal);

        let (rect, resp) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), row_height),
            egui::Sense::click(),
        );
        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            if selected {
                let bg = Color32::from_rgba_unmultiplied(
                    pal.accent.r(),
                    pal.accent.g(),
                    pal.accent.b(),
                    34,
                );
                painter.rect_filled(rect, egui::CornerRadius::same(4), bg);
            } else if resp.hovered() {
                let bg = Color32::from_rgba_unmultiplied(
                    pal.text.r(),
                    pal.text.g(),
                    pal.text.b(),
                    14,
                );
                painter.rect_filled(rect, egui::CornerRadius::same(4), bg);
            }

            // Subtle vertical indent guide lines
            for lvl in 0..depth {
                let gx = rect.left() + 8.0 + (lvl as f32) * indent_step;
                painter.line_segment(
                    [egui::pos2(gx, rect.top()), egui::pos2(gx, rect.bottom())],
                    egui::Stroke::new(1.0_f32, pal.border),
                );
            }

            let icon_rect = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 20.0 + indent, rect.center().y),
                egui::vec2(14.0, 14.0),
            );
            paint_file_glyph(painter, icon_rect, accent, pal.muted);

            painter.text(
                egui::pos2(rect.left() + 32.0 + indent, rect.center().y),
                egui::Align2::LEFT_CENTER,
                file_name,
                egui::FontId::proportional(12.5),
                pal.text,
            );
        }

        if resp.clicked() {
            *clicked_path = Some(full_path.clone());
        }
        resp.context_menu(|ui| {
            if ui.button("Open").clicked() {
                *clicked_path = Some(full_path.clone());
                ui.close_menu();
            }
            if ui.button("Pin to Agent (@file)").clicked() {
                *context_pin = Some(full_path.clone());
                ui.close_menu();
            }
            ui.separator();
            if ui.button("Rename...").clicked() {
                *context_rename = Some(full_path.clone());
                ui.close_menu();
            }
            if ui.button(RichText::new("Delete").color(pal.red)).clicked() {
                *context_delete = Some(full_path.clone());
                ui.close_menu();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_tab_tracks_dirty_state() {
        let mut tab = EditorTab::new("src/main.rs".into(), "fn main() {}".into());
        assert!(!tab.is_dirty());
        tab.content.push_str("\n// edit");
        assert!(tab.is_dirty());
    }

    #[test]
    fn org_policy_is_dormant_when_enterprise_disabled() {
        let org_pack = OrgPackState {
            policy: Some(godeep_org_pack::OrgPolicyBundle {
                org_id: "acme-eng".into(),
                org_name: "Acme Engineering".into(),
                allowed_providers: vec!["ollama".into(), "gemini".into()],
                allow_telemetry: false,
                require_license: false,
                oidc_issuer: None,
                oidc_client_id: None,
                allowed_email_domains: vec![],
            }),
            policy_source: Some(PathBuf::from("org-pack.toml")),
            license: None,
        };

        // Open-source default (Enterprise hidden): no provider is silently blocked.
        assert!(check_provider_policy(&org_pack, false, "openai").is_ok());
        assert!(check_provider_policy(&org_pack, false, "anthropic").is_ok());
        assert!(check_provider_policy(&org_pack, false, "openai_compatible").is_ok());

        // Enterprise explicitly enabled: org policy is enforced.
        assert!(check_provider_policy(&org_pack, true, "ollama").is_ok());
        assert!(check_provider_policy(&org_pack, true, "gemini").is_ok());
        assert!(check_provider_policy(&org_pack, true, "openai").is_err());
        assert!(check_provider_policy(&org_pack, true, "anthropic").is_err());
        assert!(check_provider_policy(&org_pack, true, "openai_compatible").is_err());
    }

    #[test]
    fn gutter_cache_reuses_and_invalidates_on_edit() {
        let mut cache = EditorGutterCache::default();
        let initial = "fn main() {}\n";
        let (lines1, text1) = cache.ensure(initial, hash_str(initial));
        assert_eq!(lines1, 2);
        assert_eq!(text1, " 1\n 2");

        // Same content reuses cached gutter cleanly
        let (lines2, text2) = cache.ensure(initial, hash_str(initial));
        assert_eq!(lines2, 2);
        assert_eq!(text2, " 1\n 2");

        // Edited content invalidates and recomputes
        let edited = "fn main() {\n    println!(\"hi\");\n}\n";
        let (lines3, text3) = cache.ensure(edited, hash_str(edited));
        assert_eq!(lines3, 4);
        assert_eq!(text3, " 1\n 2\n 3\n 4");
    }

    #[test]
    fn line_numbers_pad_consistently() {
        assert_eq!(format_line_numbers(1), " 1");
        assert_eq!(format_line_numbers(3), " 1\n 2\n 3");
        let ten = format_line_numbers(10);
        assert!(ten.starts_with(" 1\n 2\n"));
        assert!(ten.ends_with("\n10"));
    }

    #[test]
    fn fuzzy_match_prioritizes_basename_and_subsequence() {
        let s_app = fuzzy_match_score("app", "crates/ide-ui/src/app.rs");
        let s_other = fuzzy_match_score("app", "assets/apple_packaging/notes.txt");
        assert!(s_app.is_some());
        assert!(s_other.is_some());
        assert!(s_app.unwrap() > s_other.unwrap());
        assert!(fuzzy_match_score("zzz", "crates/ide-ui/src/app.rs").is_none());
    }
}
