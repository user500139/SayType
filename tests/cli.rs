use std::{fs, process::Command};

#[test]
fn invalid_config_exits_silently_with_actionable_log() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    fs::write(&config, b"{").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_say-type"));
    #[cfg(target_os = "macos")]
    let log = {
        cmd.env("HOME", dir.path());
        dir.path().join("Library/Logs/SayType/say-type.log")
    };
    #[cfg(windows)]
    let log = {
        cmd.env("LOCALAPPDATA", dir.path());
        dir.path().join("SayType/logs/say-type.log")
    };
    let output = cmd.arg("--config").arg(config).output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
    assert!(fs::read_to_string(log).unwrap().contains("JSON 配置无效"));
}
