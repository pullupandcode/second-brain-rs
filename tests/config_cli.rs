//! Local CLI integration checks; no server or external services required.
use std::{
    io::Write,
    process::{Command, Stdio},
};

use second_brain_rs::config::parse_config;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_second-brain-rs"))
}

#[test]
fn generates_valid_presets_without_starting_server() {
    for (flag, schema) in [
        ("--default", "_meta/framework.yaml"),
        ("--lyt", "_meta/framework.lyt.yaml"),
        ("--para", "_meta/framework.para.yaml"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let output = binary()
            .current_dir(dir.path())
            .args(["config", flag])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        let config = parse_config(&text).unwrap();
        assert_eq!(config.framework.schema_path, schema);
        assert_eq!(output.stderr, Vec::<u8>::new());
        assert!(!dir.path().join("config.toml").exists());
    }
}

#[test]
fn rejects_conflicting_or_unknown_options() {
    for args in [
        vec!["config", "--lyt", "--para"],
        vec!["config", "--default", "--lyt"],
        vec!["config", "--typo"],
        vec!["config", "-i", "--interactive"],
        vec!["--config"],
        vec!["--config", "x", "--typo"],
    ] {
        let output = binary().args(args).output().unwrap();
        assert!(!output.status.success());
        assert_eq!(output.stdout, Vec::<u8>::new());
    }
}

#[test]
fn interactive_accepts_defaults_and_preserves_existing_file() {
    for flag in ["-i", "--interactive"] {
        let dir = tempfile::tempdir().unwrap();
        let mut child = binary()
            .current_dir(dir.path())
            .args(["config", "--para", flag])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all("\n".repeat(100).as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, Vec::<u8>::new());
        let path = dir.path().join("config.toml");
        let source = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            parse_config(&source).unwrap().framework.schema_path,
            "_meta/framework.para.yaml"
        );
        let prompts = String::from_utf8(output.stderr).unwrap();
        assert!(prompts.contains("index.sqlite_path"));
        assert!(prompts.contains("audit.archive_path"));
        assert!(prompts.contains("logging.log_args"));
        let retry = binary()
            .current_dir(dir.path())
            .args(["config", flag])
            .output()
            .unwrap();
        assert!(!retry.status.success());
        assert_eq!(std::fs::read_to_string(path).unwrap(), source);
    }
}

#[test]
fn interactive_retries_invalid_values_and_escapes_strings() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = binary()
        .current_dir(dir.path())
        .args(["config", "-i"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // First four fields: listen, URL (retry), vault path, state path.
    let answers = format!(
        "\ninvalid-url\nhttps://brain.example.com\nC:\\Notes\\My \"Vault\"\n/tmp/state\n{}",
        "\n".repeat(100)
    );
    child
        .stdin
        .take()
        .unwrap()
        .write_all(answers.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let source = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    let config = parse_config(&source).unwrap();
    assert_eq!(config.vault_path, "C:\\Notes\\My \"Vault\"");
    assert_eq!(
        config.public_base_url.as_str(),
        "https://brain.example.com/"
    );
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("try again")
    );
}

#[test]
fn interactive_eof_does_not_create_file() {
    let dir = tempfile::tempdir().unwrap();
    let output = binary()
        .current_dir(dir.path())
        .args(["config", "-i"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!dir.path().join("config.toml").exists());
}

#[test]
fn interactive_edits_arrays_optional_paths_and_typed_fields() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = binary()
        .current_dir(dir.path())
        .args(["config", "-i"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Accept through auth.discovery_authorization_server, then exercise numeric,
    // array, optional-path and boolean answers, including invalid retries. The
    // empty answer after the algorithms accepts auth.allow_insecure_issuers.
    let answers = format!(
        "{}-1\n60\n[\"invalid-algorithm\"]\n[\"RS256\"]\n\n[]\n/tmp/custom.sqlite\nyes\ntrue\n[1]\n[\"**/*.tmp\"]\n{}",
        "\n".repeat(8),
        "\n".repeat(100)
    );
    child
        .stdin
        .take()
        .unwrap()
        .write_all(answers.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let source = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    let config = parse_config(&source).unwrap();
    assert_eq!(config.auth.jwks_cache_ttl_seconds, 60);
    assert_eq!(config.index.sqlite_path, "/tmp/custom.sqlite");
    assert!(config.index.watcher_polling);
    assert_eq!(config.index.ignored_globs, vec!["**/*.tmp"]);
    assert_eq!(config.index.blocked_paths, Vec::<String>::new());
}
