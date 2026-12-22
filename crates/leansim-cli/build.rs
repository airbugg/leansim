use std::{path::Path, process::Command};

const ROOT: &str = "../..";

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(ROOT)
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn revision() -> Option<String> {
    // An unpacked source archive may itself be inside an unrelated checkout.
    if !Path::new(ROOT).join(".git").exists() {
        return None;
    }
    // In a linked worktree the index and refs live in different directories.
    let inputs = git(&[
        "rev-parse",
        "--git-path",
        "HEAD",
        "--git-path",
        "index",
        "--git-path",
        "refs",
        "--git-path",
        "packed-refs",
    ])?;
    for input in inputs.lines() {
        let path = Path::new(ROOT).join(input);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    for entry in std::fs::read_dir(ROOT).ok()?.flatten() {
        let name = entry.file_name();
        if name != ".git" && name != "target" && !name.as_encoded_bytes().contains(&b'\n') {
            println!("cargo:rerun-if-changed={}", entry.path().display());
        }
    }

    let status = git(&[
        "status",
        "--porcelain=v2",
        "--branch",
        "--no-ahead-behind",
        "--ignore-submodules=all",
        "--untracked-files=normal",
    ])?;
    let commit = status.lines().next()?.strip_prefix("# branch.oid ")?;
    if !commit.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let dirty = status.lines().any(|line| !line.starts_with("# "));
    Some(format!("{commit}{}", if dirty { "-dirty" } else { "" }))
}

fn main() {
    let commit = revision().unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=LEANSIM_COMMIT={commit}");
}
