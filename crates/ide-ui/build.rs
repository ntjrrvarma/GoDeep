use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let ico_path = manifest_dir.join("..").join("..").join("assets").join("icons").join("godeep.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" || target_env != "msvc" {
        return;
    }

    let Ok(canonical_ico) = fs::canonicalize(&ico_path) else {
        println!(
            "cargo:warning=GoDeep icon not found at {}; skipping Windows EXE icon resource",
            ico_path.display()
        );
        return;
    };

    // Strip extended-length verbatim prefix (`\\?\`) because `rc.exe` rejects it.
    let ico_str = canonical_ico
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "\\\\");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let rc_file = out_dir.join("godeep_icon.rc");
    let res_file = out_dir.join("godeep_icon.res");

    if let Err(err) = fs::write(&rc_file, format!("1 ICON \"{ico_str}\"\n")) {
        println!("cargo:warning=failed to write resource script: {err}");
        return;
    }

    let Some(rc_exe) = find_windows_rc_exe() else {
        println!("cargo:warning=Windows SDK rc.exe not found; skipping EXE icon embed");
        return;
    };

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bin=godeep={}", res_file.display());
        }
        Ok(s) => {
            println!(
                "cargo:warning=rc.exe exited with status {s}; skipping EXE icon embed"
            );
        }
        Err(err) => {
            println!("cargo:warning=failed to run rc.exe: {err}");
        }
    }
}

fn find_windows_rc_exe() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = fs::read_dir(kits_bin).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path().join("x64").join("rc.exe"))
        .filter(|p| p.is_file())
        .collect();
    candidates.sort();
    candidates.pop()
}
