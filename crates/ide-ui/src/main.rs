use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use godeep_agent_core::{run_react_turn, AgentRunConfig, WorkspaceContext};
use godeep_ide_ui::platform;
use godeep_ide_ui::portal::{resolve_provider_config, serve_portal};
use godeep_ide_ui::WorkbenchShell;
use godeep_index_core::{CodebaseIndexer, WorkspaceIndex};
use godeep_llm_router::LlmRouter;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("status");

    match run_command(cmd, &args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_command(cmd: &str, args: &[String]) -> Result<(), String> {
    let dir = parse_flag(args, "--dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    match cmd {
        "status" => {
            let shell = WorkbenchShell::default_layout();
            let plat = platform::detect_platform();
            let index = WorkspaceIndex::build(&dir).map_err(|e| e.to_string())?;
            let ctx = WorkspaceContext::load(&dir).map_err(|e| e.to_string())?;

            println!("GoDeep Portable IDE ({}/{})", plat.os, plat.arch);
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
            println!("Skills loaded: {}", ctx.skills.len());
            if let Some(playbook) = &ctx.playbook {
                println!(
                    "Playbook: {} section(s), {} repo link(s)",
                    playbook.sections.len(),
                    playbook.repo_references.len()
                );
            }
            println!("\nRun `godeep portal --open` to launch the local Portal IDE.");
            Ok(())
        }

        "portal" => {
            let port = parse_flag(args, "--port")
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(7700);
            let open_browser = args.iter().any(|a| a == "--open");
            serve_portal(dir, port, open_browser).await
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

            let cfg = resolve_provider_config(provider, base_url, None)?;
            let router = LlmRouter::new(cfg).map_err(|e| e.to_string())?;
            let index = WorkspaceIndex::build(&dir).map_err(|e| e.to_string())?;
            let ctx = WorkspaceContext::load(&dir).map_err(|e| e.to_string())?;

            let mut run_cfg = AgentRunConfig::new(model);
            run_cfg.auto_apply_edits = auto_apply;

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
                "GoDeep — Portable Pure-Rust AI IDE (macOS & Windows)\n\n\
                 USAGE:\n  \
                   godeep status [--dir <path>]\n  \
                   godeep portal [--port 7700] [--dir <path>] [--open]\n  \
                   godeep index [--dir <path>]\n  \
                   godeep search <query> [--dir <path>]\n  \
                   godeep ask \"<prompt>\" [--provider ollama|openai|anthropic|gemini] [--model <name>] [--apply]\n"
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
