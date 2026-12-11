//! `--stream` end to end: the real binary, with a fake `claude` first on
//! the PATH that writes `stream-json` as Claude Code does, so no model is
//! asked. Each run reads JSON lines back off stdout.

use serde_json::{Value, json};
use std::{
    fs,
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::PathBuf,
    process::{Command, Stdio},
};

/// A scratch directory, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("changewalk-{name}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(dir.join("bin")).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    /// A fake `claude` that runs `script` with the prompt on stdin.
    fn claude(&self, script: &str) {
        let file = self.0.join("bin/claude");
        fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn handoff(&self, value: Value) -> PathBuf {
        let file = self.0.join("handoff.json");
        fs::write(&file, value.to_string()).unwrap();
        file
    }

    /// Runs changewalk with `args`, `input` on stdin, and only the fake
    /// `claude` to reach a model; returns the JSON lines and the exit code.
    fn run(&self, args: &[&str], input: &str) -> (Vec<Value>, i32) {
        let path = format!("{}:/usr/bin:/bin", self.0.join("bin").display());
        let mut child = Command::new(env!("CARGO_BIN_EXE_changewalk"))
            .args(args)
            .env("PATH", path)
            .env("HOME", &self.0)
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("CHANGEWALK_MODEL")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        let lines = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("not JSON: {line}")))
            .collect();
        (lines, output.status.code().unwrap_or(-1))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

/// `claude`'s stream-json line for one piece of text.
fn delta(text: &str) -> String {
    let line = json!({"type": "stream_event", "event": {"type": "content_block_delta",
        "delta": {"type": "text_delta", "text": text}}});
    format!("echo '{line}'")
}

fn result(text: &str) -> String {
    let line =
        json!({"type": "result", "is_error": false, "result": text, "stop_reason": "end_turn"});
    format!("echo '{line}'")
}

#[test]
fn ask_streams_each_piece_then_the_whole_text() {
    let scratch = Scratch::new("ask-stream");
    scratch.claude(&format!(
        "cat > /dev/null\n{}\n{}\n{}",
        delta("Fair "),
        delta("point."),
        result("Fair point.")
    ));
    let handoff = scratch.handoff(
        json!({"schema": 2, "iid": 1, "title": "t", "source_branch": "f",
        "target_branch": "main", "web_url": "", "forge": "gitlab"}),
    );
    let context =
        json!({"own_name": "Ada", "notes": [{"author": "Bo", "body": "Why?"}]}).to_string();

    let (lines, code) = scratch.run(
        &[
            "ask",
            "general-reply",
            "--handoff",
            handoff.to_str().unwrap(),
            "--stream",
        ],
        &context,
    );
    assert_eq!(code, 0, "{lines:?}");
    assert_eq!(
        lines,
        [
            json!({"delta": "Fair "}),
            json!({"delta": "point."}),
            json!({"text": "Fair point."})
        ]
    );

    // Without --stream the same ask is one document.
    let (lines, _) = scratch.run(
        &[
            "ask",
            "general-reply",
            "--handoff",
            handoff.to_str().unwrap(),
            "--json",
        ],
        &context,
    );
    assert_eq!(lines, [json!({"text": "Fair point."})]);
}

#[test]
fn a_failed_stream_ends_with_the_error_json_and_the_claude_hint() {
    let scratch = Scratch::new("ask-fail");
    scratch.claude("cat > /dev/null\necho \"error: unknown option '--tools'\" >&2\nexit 1");
    let handoff = scratch.handoff(
        json!({"schema": 2, "iid": 1, "title": "t", "source_branch": "f",
        "target_branch": "main", "web_url": "", "forge": "gitlab"}),
    );

    let (lines, code) = scratch.run(
        &[
            "ask",
            "summary",
            "--handoff",
            handoff.to_str().unwrap(),
            "--stream",
        ],
        "{}",
    );
    assert_eq!(code, 1);
    let error = &lines.last().unwrap()["error"];
    assert_eq!(error["code"], json!("model"), "{lines:?}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("unknown option '--tools'"), "{message}");
    assert!(message.contains("claude update"), "{message}");
}
