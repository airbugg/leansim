use std::process::Command;

// `watch` slims a whole fleet, so a UDID argument must be refused before any simulator is touched.
#[test]
fn watch_refuses_positional_arguments() {
    let output = Command::new(env!("CARGO_BIN_EXE_leansim"))
        .env_clear()
        .args(["watch", "8C1A2B3C-0000-4000-8000-000000000000"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("watch takes no arguments"), "{stderr}");
    assert!(output.stdout.is_empty());
}
