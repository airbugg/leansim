// These run the real binary, so its settings files land in the account's own cache folder.
// CACHE is fixed to keep them to a few small files that every run reuses.
#![allow(clippy::disallowed_methods)]

use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Output};

const CACHE: &str = "/tmp/leansim test cache";

fn build(env: &[(&str, &str)], options: &[&str], command: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_leansim"))
        .env_clear()
        // The user that runs the checks on our Mac has no home folder in its account record.
        .envs(std::env::var_os("HOME").map(|home| ("HOME", home)))
        .envs(env.iter().copied())
        .args(["build", "--cache-dir", CACHE])
        .args(options)
        .args(command)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// What a wrapped command sees in its environment.
fn child_env(env: &[(&str, &str)], options: &[&str], name: &str) -> Option<String> {
    let output = build(env, options, &["--", "/usr/bin/env"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let prefix = format!("{name}=");
    text(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix(&prefix).map(String::from))
}

#[test]
fn command_sees_the_settings_file() {
    let file = child_env(&[], &["--cache-limit", "7G"], "XCODE_XCCONFIG_FILE").unwrap();
    let settings = std::fs::read_to_string(file).unwrap();
    for line in [
        "COMPILATION_CACHE_ENABLE_CACHING[sdk=*simulator*] = YES",
        "COMPILATION_CACHE_CAS_PATH[sdk=*simulator*] = /tmp/leansim test cache",
        "COMPILATION_CACHE_LIMIT_SIZE[sdk=*simulator*] = 7G",
    ] {
        assert!(settings.lines().any(|l| l == line), "{settings}");
    }
}

#[test]
fn arguments_exit_code_and_signal_are_the_commands_own() {
    let script = r#"printf '%s|' "$@"; exit 7"#;
    let command = [
        "--", "/bin/sh", "-c", script, "sh", "a b", "$HOME", "*", "--",
    ];
    let output = build(&[], &[], &command);
    assert_eq!(text(&output.stdout), "a b|$HOME|*|--|");
    assert_eq!(output.status.code(), Some(7));
    let output = build(&[], &[], &["--", "/bin/sh", "-c", "kill -TERM $$"]);
    assert_eq!(output.status.signal(), Some(15));
}

#[test]
fn test_builds_leave_gradle_alone() {
    // The command may be a release build, such as `./gradlew bundleRelease`.
    let output = build(&[], &["--test-build"], &["--", "/usr/bin/env"]);
    let env = text(&output.stdout);
    assert!(env.contains("XCODE_XCCONFIG_FILE="), "{env}");
    assert!(!env.contains("GRADLE"), "{env}");
}

#[test]
fn print_env_gives_a_shell_the_same_environment() {
    let output = build(&[], &["--test-build", "--print-env"], &[]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let shell = Command::new("/bin/sh")
        .env_clear()
        .args(["-c", r#"eval "$1"; exec /usr/bin/env"#, "sh"])
        .arg(text(&output.stdout))
        .output()
        .unwrap();
    let seen = text(&shell.stdout);
    let value = child_env(&[], &["--test-build"], "XCODE_XCCONFIG_FILE").unwrap();
    let line = format!("XCODE_XCCONFIG_FILE={value}");
    assert!(seen.lines().any(|l| l == line), "{seen}");
}

#[test]
fn refusals_run_nothing() {
    let echo = ["--", "/bin/echo", "ran"];
    for (options, command, reason) in [
        (
            &[][..],
            &["--", "/bin/echo", "xcodebuild", "archive"][..],
            "archive",
        ),
        (
            &[],
            &["--", "/bin/echo", "xcodebuild", "-exportArchive"],
            "archive",
        ),
        (&["--cache-limit", "0G"], &echo, "--cache-limit"),
        (&["--cache-dir", "relative"], &echo, "absolute"),
        (&["--cache-dir", "/a$(HOME)"], &echo, "/a$(HOME)"),
        (&["--no-such-option"], &echo, "--no-such-option"),
        (&["--print-env"], &echo, "--print-env"),
        (&[], &[], "required"),
        (&[], &["--", "/nonexistent/tool"], "/nonexistent/tool"),
    ] {
        // Only one --cache-dir is allowed, so this case replaces the shared one.
        let output = if options.first() == Some(&"--cache-dir") {
            Command::new(env!("CARGO_BIN_EXE_leansim"))
                .env_clear()
                .arg("build")
                .args(options)
                .args(command)
                .output()
                .unwrap()
        } else {
            build(&[], options, command)
        };
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{options:?} {command:?}");
        assert!(
            stderr.starts_with("leansim: ") && stderr.contains(reason),
            "{stderr}"
        );
        assert!(output.stdout.is_empty(), "{options:?} {command:?}");
    }
}

#[test]
fn swift_sharing_follows_the_xcode_version() {
    let root = std::env::temp_dir().join(format!("leansim-test-build-{}", std::process::id()));
    let contents = root.join("Xcode.app/Contents");
    std::fs::create_dir_all(contents.join("Developer")).unwrap();
    let developer = contents.join("Developer");
    let run = |version: &str, options: &[&str], command: &[&str]| {
        std::fs::write(
            contents.join("version.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
                <key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"#
            ),
        )
        .unwrap();
        let env = [("DEVELOPER_DIR", developer.to_str().unwrap())];
        build(&env, options, command)
    };
    let echo = ["--", "/bin/echo", "ran"];
    let (old, new) = (
        run("27.1", &["--worktrees"], &echo),
        run("27.2", &["--worktrees"], &echo),
    );
    let show = ["--", "/bin/sh", "-c", r#"cat "$XCODE_XCCONFIG_FILE""#];
    let (old_default, new_default) = (run("27.1", &[], &show), run("27.2", &[], &show));
    std::fs::remove_dir_all(&root).unwrap();
    assert!(!text(&old_default.stdout).contains("PREFIX_MAPPING"));
    let settings = text(&new_default.stdout);
    assert!(
        settings.contains("SWIFT_OTHER_PREFIX_MAPPINGS"),
        "{settings}"
    );
    assert!(!settings.contains("PROJECT_PREFIX_MAPPING"), "{settings}");

    assert_eq!(old.status.code(), Some(1));
    assert!(old.stdout.is_empty() && text(&old.stderr).contains("27.1"));
    assert_eq!(text(&new.stdout), "ran\n");
    assert!(text(&new.stderr).contains("breakpoints"));

    let env = [("DEVELOPER_DIR", "/nonexistent")];
    let unknown = build(&env, &["--worktrees"], &["--", "/bin/echo", "ran"]);
    assert_eq!(unknown.status.code(), Some(1));
}

#[test]
fn ccache_conflict_is_a_warning() {
    let output = build(&[("USE_CCACHE", "1")], &[], &["--", "/bin/echo", "ran"]);
    assert_eq!(text(&output.stdout), "ran\n");
    assert!(text(&output.stderr).contains("USE_CCACHE"));
}
