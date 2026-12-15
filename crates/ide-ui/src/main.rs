#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use godeep_agent_core::{run_react_turn, AgentRunConfig, WorkspaceContext};
use godeep_comms_suite::WorkInboxStore;
use godeep_ide_ui::app::run_desktop;
use godeep_ide_ui::config::resolve_provider_config;
use godeep_ide_ui::platform;
use godeep_ide_ui::WorkbenchShell;
use godeep_index_core::{CodebaseIndexer, WorkspaceIndex};
use godeep_llm_router::LlmRouter;
use godeep_mcp_host::discover_mcp_servers;
use godeep_org_pack::OrgPackState;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let first = args.first().map(String::as_str);

    let dir = parse_flag(&args, "--dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    // Default (no subcommand or `--dir <path>`): launch the native GPU desktop IDE.
    if first.is_none() || first == Some("--dir") || first == Some("gui") {
        return match run_desktop(dir) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        };
    }

    let cmd = first.unwrap_or("status");
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(err) => {
            eprintln!("error: failed to start runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    match rt.block_on(run_cli(cmd, &args, dir)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_cli(cmd: &str, args: &[String], dir: PathBuf) -> Result<(), String> {
    match cmd {
        "status" => {
            let shell = WorkbenchShell::default_layout();
            let plat = platform::detect_platform();
            let index = WorkspaceIndex::build(&dir).map_err(|e| e.to_string())?;
            let ctx = WorkspaceContext::load(&dir).map_err(|e| e.to_string())?;

            println!("GoDeep Native Desktop IDE ({}/{})", plat.os, plat.arch);
            println!("Workspace: {}", dir.display());
            println!(
                "Platform: shell={}, shortcut={}",
                plat.default_shell, plat.primary_modifier
            );
            println!("Panels: {:?}", shell.active_panels);
            println!(
                "Index: {} file(s), {} symbol(s), blake3={}",
                index.file_count(),
                index.symbol_count(),
                &index.root_hash().to_hex()[..16]
            );
            let rule_names: Vec<&str> = ctx.rules.iter().map(|r| r.name.as_str()).collect();
            println!("Active rules: {} ({})", ctx.rules.len(), rule_names.join(", "));
            let mcp_servers = discover_mcp_servers(&dir);
            let org_pack = OrgPackState::load(&dir);
            let inbox = WorkInboxStore::load(&dir);
            println!("Skills loaded: {}", ctx.skills.len());
            println!("MCP servers configured: {}", mcp_servers.len());
            println!("Org pack: {}", org_pack.summary_label());
            println!("Work inbox: {} unresolved item(s)", inbox.unresolved_count());
            if let Some(playbook) = &ctx.playbook {
                println!(
                    "Playbook: {} section(s), {} repo link(s)",
                    playbook.sections.len(),
                    playbook.repo_references.len()
                );
            }
            println!("\nRun `godeep` to launch the native GPU desktop application.");
            Ok(())
        }

        "index" => {
            let index = WorkspaceIndex::build(&dir).map_err(|e| e.to_string())?;
            println!("root: {}", dir.display());
            println!("blake3: {}", index.root_hash());
            println!("files: {}", index.file_count());
            println!("symbols: {}", index.symbol_count());
            Ok(())
        }

        "search" => {
            let query = args
                .get(1)
                .filter(|s| !s.starts_with("--"))
                .ok_or_else(|| "usage: godeep search <query> [--dir <path>]".to_string())?;
            let index = WorkspaceIndex::build(&dir).map_err(|e| e.to_string())?;
            let hits = index.search_lexical(query, 50).map_err(|e| e.to_string())?;
            for hit in hits {
                println!("{}:{}: {}", hit.path.display(), hit.line, hit.preview);
            }
            Ok(())
        }

        "ask" => {
            let prompt = args
                .get(1)
                .filter(|s| !s.starts_with("--"))
                .ok_or_else(|| {
                    "usage: godeep ask \"<prompt>\" [--provider ollama|openai|anthropic|gemini] [--model <name>] [--apply]".to_string()
                })?;
            let provider = parse_flag(args, "--provider").unwrap_or("ollama");
            let model = parse_flag(args, "--model").unwrap_or("qwen2.5-coder:7b");
            let base_url = parse_flag(args, "--base-url");
            let auto_apply = args.iter().any(|a| a == "--apply");
            let allow_checks = args.iter().any(|a| a == "--verify");

            let cfg = resolve_provider_config(provider, base_url, None)?;
            let router = LlmRouter::new(cfg).map_err(|e| e.to_string())?;
            let index = WorkspaceIndex::build(&dir).map_err(|e| e.to_string())?;
            let ctx = WorkspaceContext::load(&dir).map_err(|e| e.to_string())?;

            let mut run_cfg = AgentRunConfig::new(model);
            run_cfg.auto_apply_edits = auto_apply;
            run_cfg.allow_check_commands = allow_checks;

            let result = run_react_turn(&router, &dir, &index, &ctx, prompt, &run_cfg)
                .await
                .map_err(|e| e.to_string())?;

            for step in &result.steps {
                if let Some(call) = &step.tool_call {
                    println!("[tool] {} {}", call.name, call.args);
                }
            }
            for diff in &result.proposed_diffs {
                println!(
                    "\n--- Diff: {} (+{}/-{}) ---\n{}",
                    diff.path.display(),
                    diff.insertions,
                    diff.deletions,
                    diff.unified
                );
            }
            println!("\n{}", result.final_answer);
            Ok(())
        }

        "-h" | "--help" | "help" => {
            println!(
                "GoDeep — Pure-Rust GPU Native AI IDE (macOS & Windows)\n\n\
                 USAGE:\n  \
                   godeep [--dir <path>]               Launch the native GPU desktop IDE\n  \
                   godeep status [--dir <path>]        Print index, rules, and skill summary\n  \
                   godeep index [--dir <path>]         Print blake3 Merkle index\n  \
                   godeep search <query> [--dir <path>] Fast regex search\n  \
                   godeep ask \"<prompt>\" [--provider ollama|openai|anthropic|gemini] [--model <name>] [--apply] [--verify]\n"
            );
            Ok(())
        }

        other => Err(format!(
            "unknown command `{other}` (run `godeep --help` for usage)"
        )),
    }
}

fn parse_flag<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
}
