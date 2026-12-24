use serde_json::Value;
use std::process::Command;

// Catalogs, profiles and argument parsing are independent of the account's AVD directories.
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
    let output = run(&["categories"]);
    assert!(output.status.success());
    let categories: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    let aggressive = categories
        .iter()
        .find(|c| c["name"] == "aggressive")
        .unwrap();
    assert_eq!(aggressive["default"], false);
    assert_eq!(aggressive["packages"][0], "com.android.vending");
    let warning = aggressive["warning"].as_str().unwrap();
    assert!(warning.contains("Chrome and the Play Store"));
    assert!(warning.contains("Custom Tabs, browser intents and Play-backed GMS APIs"));
    for cmd in ["list", "doctor", "measure", "on", "off", "status"] {
        assert!(!run(&[cmd, "--not-an-option"]).status.success());
    }
}
