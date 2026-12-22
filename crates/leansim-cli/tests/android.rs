use serde_json::Value;
use std::process::Command;

// Only profiles and argument parsing are independent of the account's AVD directories.
#[test]
fn isolated_android_cli() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_leansim"))
            .env_clear()
            .env("LEANSIM_BOOT_TIMEOUT", "invalid-apple-setting")
            .arg("android")
            .args(args)
            .arg("--json")
            .output()
            .unwrap()
    };
    let output = run(&["profiles", "--api", "37", "--host", "linux-x86_64"]);
    assert!(output.status.success());
    let profiles: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(profiles[1]["gpu"], "software");
    assert_eq!(profiles[2]["images"][0], "aosp_atd");
    for cmd in ["list", "doctor", "measure"] {
        assert!(!run(&[cmd, "--not-an-option"]).status.success());
    }
}
