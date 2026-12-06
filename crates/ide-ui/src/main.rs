use std::env;

use godeep_agent_core::skill_loader::WorkspaceContext;
use godeep_ide_ui::WorkbenchShell;

fn main() {
    let cwd = env::current_dir().unwrap_or_else(|_| ".".into());
    let shell = WorkbenchShell::default_layout();

    println!("GoDeep IDE Shell (headless bootstrap)");
    println!("Workspace root: {}", cwd.display());
    println!("Active panels: {:?}", shell.active_panels);

    match WorkspaceContext::load(&cwd) {
        Ok(ctx) => {
            println!("Loaded {} skill(s)", ctx.skills.len());
            if let Some(playbook) = &ctx.playbook {
                println!(
                    "Loaded playbook ({} section(s), {} repo link(s))",
                    playbook.sections.len(),
                    playbook.repo_references.len()
                );
            }
        }
        Err(err) => {
            eprintln!("Warning: could not load workspace context: {err}");
        }
    }
}
