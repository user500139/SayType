use std::{fs, process::Command};

#[test]
fn personal_default_and_explicit_override_report_the_selected_configs_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_say-type"));
    #[cfg(target_os = "macos")]
    let (config_dir, log) = {
        cmd.env("HOME", dir.path());
        (
            dir.path().join("Library/Application Support/SayType"),
            dir.path().join("Library/Logs/SayType/say-type.log"),
        )
    };
    #[cfg(windows)]
    let (config_dir, log) = {
        cmd.env("LOCALAPPDATA", dir.path());
        (
            dir.path().join("SayType"),
            dir.path().join("SayType/logs/say-type.log"),
        )
    };
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.json"),
        br#"{"hotkey":"F8","transcription":{"active":"missing-personal-plugin","providers":{}}}"#,
    )
    .unwrap();
    let explicit = dir.path().join("override.json");
    fs::write(&explicit, b"{").unwrap();

    let verify_failure = |cmd: &mut Command, expected: &str| {
        let output = cmd.output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
        let contents = fs::read_to_string(&log).unwrap();
        assert!(
            contents.lines().last().unwrap().contains(expected),
            "{contents}"
        );
    };
    verify_failure(&mut cmd, "missing-personal-plugin");
    verify_failure(cmd.arg("--config").arg(explicit), "JSON 配置无效");
}
