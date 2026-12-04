//! How changewalk reaches a model: the one place that finds a key or the
//! `claude` command, picks the model, and asks. The reading order, its
//! notes, and the editors' reply and summary drafts all come through here.

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Deserialize;
use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

/// The model every request uses unless `CHANGEWALK_MODEL`, or a more
/// specific variable, names another.
pub const DEFAULT_MODEL: &str = "claude-sonnet-5-5";

/// How long a model may write nothing before the request is given up.
/// Replies stream, so a long one is fine as long as it keeps coming.
const IDLE_TIMEOUT: Duration = Duration::from_secs(180);

/// Where the `claude` command is installed besides the PATH. An editor
/// started from the Dock runs changewalk with a short PATH, so these are
/// looked in too.
pub fn usual_bin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".claude/local"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs
}

/// How the model is reached.
pub enum ModelAccess {
    /// The Anthropic API, billed to this key.
    ApiKey(String),
    /// The `claude` command (Claude Code) at this path, billed to the
    /// account it is signed in with. It needs no key.
    ClaudeCli(PathBuf),
}

impl ModelAccess {
    /// The key when `ANTHROPIC_API_KEY` is set, else the `claude` command.
    /// The key comes first because `claude` itself puts it first.
    pub fn find() -> Option<Self> {
        if let Ok(api_key) = std::env::var("ANTHROPIC_API_KEY")
            && !api_key.is_empty()
        {
            return Some(Self::ApiKey(api_key));
        }
        find_claude().map(Self::ClaudeCli)
    }
}

/// The `claude` command: on the PATH, else in one of [`usual_bin_dirs`].
pub fn find_claude() -> Option<PathBuf> {
    let name = format!("claude{}", std::env::consts::EXE_SUFFIX);
    let on_path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    on_path
        .into_iter()
        .chain(usual_bin_dirs())
        .map(|dir| dir.join(&name))
        .find(|candidate| candidate.is_file())
}

/// The model to use: `var` when set, else `CHANGEWALK_MODEL`, else
/// [`DEFAULT_MODEL`].
pub fn model_from(var: Option<&str>) -> String {
    var.and_then(|var| std::env::var(var).ok())
        .or_else(|| std::env::var("CHANGEWALK_MODEL").ok())
        .filter(|model| !model.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.to_string())
}

/// One question to the model, returning the text of its reply.
pub fn ask(access: &ModelAccess, model: &str, prompt: &str) -> Result<String> {
    ask_streaming(access, model, prompt, &mut |_| {})
}

/// One question to the model, handing each piece of the reply to `on_text`
/// as it arrives, and returning the whole text.
pub fn ask_streaming(
    access: &ModelAccess,
    model: &str,
    prompt: &str,
    on_text: &mut dyn FnMut(&str),
) -> Result<String> {
    match access {
        ModelAccess::ApiKey(api_key) => ask_api(api_key, model, prompt, on_text),
        ModelAccess::ClaudeCli(claude) => ask_claude_cli(claude, model, prompt, on_text),
    }
}

/// One run of `claude` in print mode, streaming its text. It runs as a
/// plain model call: no tools, no MCP servers, no skills, no saved
/// session, and no thinking, in a directory with no project instructions.
fn ask_claude_cli(
    claude: &Path,
    model: &str,
    prompt: &str,
    on_text: &mut dyn FnMut(&str),
) -> Result<String> {
    let mut child = Command::new(claude)
        .args(["--print", "--model", model])
        .args(["--output-format", "stream-json", "--verbose"])
        .arg("--include-partial-messages")
        .args(["--tools", "", "--strict-mcp-config"])
        .args(["--disable-slash-commands", "--no-session-persistence"])
        .args([
            "--system-prompt",
            "Reply with what the message asks for and nothing else.",
        ])
        .env("MAX_THINKING_TOKENS", "0")
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {}", claude.display()))?;

    // Feed stdin and drain stdout and stderr on threads, so that no pipe
    // can block another and a silent `claude` can time out.
    let mut stdin = child.stdin.take().context("claude has no stdin")?;
    let stdout = child.stdout.take().context("claude has no stdout")?;
    let mut stderr = child.stderr.take().context("claude has no stderr")?;
    let prompt = prompt.to_owned();
    std::thread::spawn(move || stdin.write_all(prompt.as_bytes()).ok());
    let errors = std::thread::spawn(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).ok();
        text
    });
    let (lines_tx, lines_rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut stream = ClaudeStream::default();
    let result = loop {
        match lines_rx.recv_timeout(IDLE_TIMEOUT) {
            Ok(line) => match stream.push(&line, on_text) {
                Ok(true) => break Ok(stream.text()),
                Ok(false) => {}
                Err(error) => break Err(error),
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {
                child.kill().ok();
                break Err(anyhow!("asking {model} through claude: no reply in time"));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err(anyhow!(
                    "claude gave no reply; run it in a terminal to check that it is signed in"
                ));
            }
        }
    };
    child.wait().ok();
    let stderr = errors.join().unwrap_or_default();
    result
        .map_err(|error| with_claude_stderr(error, &stderr))
        .with_context(|| format!("asking {model} through claude"))
}

/// The text so far of `claude --output-format stream-json`, read a line at
/// a time.
#[derive(Default)]
struct ClaudeStream {
    text: String,
    /// The whole reply, from the closing line, for a `claude` that sent no
    /// pieces as it went.
    result: Option<String>,
}

impl ClaudeStream {
    /// Reads one line. True when the reply is complete; an error the
    /// command reports, or a reply cut short, is an error here.
    fn push(&mut self, line: &str, on_text: &mut dyn FnMut(&str)) -> Result<bool> {
        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum Line {
            StreamEvent {
                event: Event,
            },
            Result {
                #[serde(default)]
                is_error: bool,
                #[serde(default)]
                result: String,
                #[serde(default)]
                stop_reason: Option<String>,
            },
            #[serde(other)]
            Other,
        }
        #[derive(Deserialize)]
        struct Event {
            #[serde(default)]
            delta: Option<Delta>,
        }
        #[derive(Deserialize)]
        struct Delta {
            #[serde(default)]
            text: Option<String>,
        }

        // A line that is not JSON is noise from a hook or a wrapper script.
        let Ok(line) = serde_json::from_str::<Line>(line) else {
            return Ok(false);
        };
        match line {
            Line::StreamEvent { event } => {
                if let Some(text) = event.delta.and_then(|delta| delta.text) {
                    on_text(&text);
                    self.text.push_str(&text);
                }
                Ok(false)
            }
            Line::Result {
                is_error: true,
                result,
                ..
            } => {
                let message: String = result.chars().take(300).collect();
                bail!("claude reported an error: {message}")
            }
            Line::Result {
                stop_reason,
                result,
                ..
            } => {
                if stop_reason.as_deref() == Some("max_tokens") {
                    bail!("the model ran out of tokens before finishing the list");
                }
                if self.text.is_empty() && !result.is_empty() {
                    on_text(&result);
                }
                self.result = Some(result);
                if self.text().trim().is_empty() {
                    bail!("the model replied with no text");
                }
                Ok(true)
            }
            Line::Other => Ok(false),
        }
    }

    fn text(&self) -> String {
        if self.text.is_empty() {
            self.result.clone().unwrap_or_default()
        } else {
            self.text.clone()
        }
    }
}

/// A failed `claude` run, said by its stderr when that says why: an
/// unknown flag on an old `claude`, say. With nothing on stderr, the
/// failure stands as it is.
fn with_claude_stderr(error: anyhow::Error, stderr: &str) -> anyhow::Error {
    let Some(line) = first_meaningful_line(stderr) else {
        return error;
    };
    let hint = if line.contains("unknown option") || line.contains("unknown argument") {
        "; `claude` may be too old for changewalk, run `claude update`"
    } else if line.to_ascii_lowercase().contains("login") {
        "; run `claude` and sign in"
    } else {
        ""
    };
    anyhow!("claude failed: {line}{hint}")
}

/// The first line of `text` with something to say, cut to a status line.
fn first_meaningful_line(text: &str) -> Option<String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| line.chars().any(char::is_alphanumeric))?;
    Some(line.chars().take(200).collect())
}

/// One round trip to the Anthropic messages API, streaming the text.
/// Thinking is turned off, since the replies are JSON lists and thinking
/// spends the token budget; models differ in how it is turned off, so the
/// other form is tried when the first is refused.
fn ask_api(
    api_key: &str,
    model: &str,
    prompt: &str,
    on_text: &mut dyn FnMut(&str),
) -> Result<String> {
    match ask_with_thinking(api_key, model, prompt, "disabled", on_text) {
        Err(error) if error.to_string().contains("between_tools") => {
            ask_with_thinking(api_key, model, prompt, "between_tools", on_text)
        }
        result => result,
    }
}

fn ask_with_thinking(
    api_key: &str,
    model: &str,
    prompt: &str,
    thinking: &str,
    on_text: &mut dyn FnMut(&str),
) -> Result<String> {
    let response = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(IDLE_TIMEOUT)
        .build()
        .post("https://api.anthropic.com/v1/messages")
        .set("x-api-key", api_key)
        .set("anthropic-version", "2023-06-01")
        .send_json(serde_json::json!({
            "model": model,
            "max_tokens": 16_000,
            "stream": true,
            "thinking": {"type": thinking},
            "messages": [{"role": "user", "content": prompt}],
        }))
        .map_err(|error| match error {
            ureq::Error::Status(code, response) => {
                let body = response.into_string().unwrap_or_default();
                let body: String = body.chars().take(300).collect();
                anyhow!("asking {model}: status {code}: {body}")
            }
            other => anyhow!("asking {model}: {other}"),
        })?;
    let mut stream = ApiStream::default();
    for line in BufReader::new(response.into_reader()).lines() {
        let line = line.with_context(|| format!("asking {model}: the reply stopped early"))?;
        if stream
            .push(&line, on_text)
            .with_context(|| format!("asking {model}"))?
        {
            break;
        }
    }
    stream.finish().with_context(|| format!("asking {model}"))
}

/// The text so far of the messages API's server-sent events.
#[derive(Default)]
struct ApiStream {
    text: String,
    stop_reason: Option<String>,
}

impl ApiStream {
    /// Reads one line of the event stream. True once the message is done.
    fn push(&mut self, line: &str, on_text: &mut dyn FnMut(&str)) -> Result<bool> {
        let Some(data) = line.strip_prefix("data:") else {
            return Ok(false);
        };
        let event: serde_json::Value = serde_json::from_str(data.trim())
            .context("the model reply is not the expected JSON")?;
        match event["type"].as_str() {
            Some("content_block_delta") => {
                if let Some(text) = event["delta"]["text"].as_str() {
                    on_text(text);
                    self.text.push_str(text);
                }
            }
            Some("message_delta") => {
                if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(reason.to_string());
                }
            }
            Some("message_stop") => return Ok(true),
            Some("error") => {
                let message: String = event["error"]["message"]
                    .as_str()
                    .unwrap_or("unknown error")
                    .chars()
                    .take(300)
                    .collect();
                bail!("the model reported an error: {message}");
            }
            _ => {}
        }
        Ok(false)
    }

    fn finish(self) -> Result<String> {
        if self.stop_reason.as_deref() == Some("max_tokens") {
            bail!("the model ran out of tokens before finishing the list");
        }
        if self.text.trim().is_empty() {
            bail!("the model replied with no text");
        }
        Ok(self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `lines` to a claude stream, returning the pieces handed on
    /// and the outcome.
    fn read_claude(lines: &[&str]) -> (Vec<String>, Result<String>) {
        let mut pieces = Vec::new();
        let mut stream = ClaudeStream::default();
        for line in lines {
            match stream.push(line, &mut |text| pieces.push(text.to_string())) {
                Ok(true) => return (pieces, Ok(stream.text())),
                Ok(false) => {}
                Err(error) => return (pieces, Err(error)),
            }
        }
        (pieces, Err(anyhow!("no end")))
    }

    #[test]
    fn a_claude_stream_gives_its_text_as_it_comes_then_its_end() {
        let (pieces, text) = read_claude(&[
            r#"{"type":"system","subtype":"init"}"#,
            "a hook printed this",
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"[{\"pa"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"th\": 1}]"}}}"#,
            r#"{"type":"result","is_error":false,"result":"[{\"path\": 1}]","stop_reason":"end_turn"}"#,
        ]);
        assert_eq!(pieces, ["[{\"pa", "th\": 1}]"]);
        assert_eq!(text.unwrap(), "[{\"path\": 1}]");
    }

    #[test]
    fn a_claude_error_or_a_cut_reply_is_an_error() {
        let (_, failed) =
            read_claude(&[r#"{"type":"result","is_error":true,"result":"Not logged in"}"#]);
        assert!(format!("{:#}", failed.unwrap_err()).contains("Not logged in"));
        let (_, cut) =
            read_claude(&[r#"{"type":"result","result":"[","stop_reason":"max_tokens"}"#]);
        assert!(cut.is_err());
        let (_, empty) = read_claude(&[r#"{"type":"result","result":" "}"#]);
        assert!(empty.is_err());
        // A `claude` that sends no pieces still gives its whole reply.
        let (pieces, whole) = read_claude(&[r#"{"type":"result","result":"[]"}"#]);
        assert_eq!(
            (pieces, whole.unwrap()),
            (vec!["[]".to_string()], "[]".to_string())
        );
    }

    #[test]
    fn a_failed_claude_run_says_what_its_stderr_said() {
        let error = with_claude_stderr(
            anyhow!("the reply is not the expected JSON"),
            "\n  error: unknown option '--tools'\n",
        )
        .to_string();
        assert!(error.contains("unknown option '--tools'"), "{error}");
        assert!(error.contains("claude update"), "{error}");
        let error = with_claude_stderr(anyhow!("x"), "Please run /login first").to_string();
        assert!(error.contains("sign in"), "{error}");
        // Nothing on stderr: the failure's own reason stands.
        let error = with_claude_stderr(anyhow!("the reply is not the expected JSON"), " \n");
        assert!(error.to_string().contains("not the expected JSON"));
    }

    #[test]
    fn the_api_stream_gives_its_text_and_reports_a_cut_or_an_error() {
        let mut pieces = Vec::new();
        let mut stream = ApiStream::default();
        let mut on_text = |text: &str| pieces.push(text.to_string());
        for line in [
            "event: message_start",
            r#"data: {"type":"message_start","message":{}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"lo"}}"#,
            r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
        ] {
            assert!(!stream.push(line, &mut on_text).unwrap());
        }
        assert!(
            stream
                .push(r#"data: {"type":"message_stop"}"#, &mut on_text)
                .unwrap()
        );
        assert_eq!(stream.finish().unwrap(), "Hello");
        assert_eq!(pieces, ["Hel", "lo"]);

        let mut cut = ApiStream::default();
        cut.push(
            r#"data: {"type":"content_block_delta","delta":{"text":"["}}"#,
            &mut |_| {},
        )
        .unwrap();
        cut.push(
            r#"data: {"type":"message_delta","delta":{"stop_reason":"max_tokens"}}"#,
            &mut |_| {},
        )
        .unwrap();
        assert!(cut.finish().is_err());
        let error = ApiStream::default()
            .push(
                r#"data: {"type":"error","error":{"message":"Overloaded"}}"#,
                &mut |_| {},
            )
            .unwrap_err();
        assert!(error.to_string().contains("Overloaded"));
    }

    /// The usual install directories come after the PATH, so a `claude`
    /// the user put first on their PATH wins.
    #[test]
    fn claude_is_looked_for_in_the_usual_install_dirs_too() {
        let dirs = usual_bin_dirs();
        assert!(dirs.iter().any(|dir| dir.ends_with(".local/bin")));
        assert!(dirs.iter().any(|dir| dir.ends_with(".claude/local")));
        assert!(dirs.contains(&PathBuf::from("/opt/homebrew/bin")));
    }

    /// Asks the `claude` command for a real reply, on the account it is
    /// signed in with. Run it by hand:
    ///
    /// ```sh
    /// cargo test -- --ignored live_claude
    /// ```
    #[test]
    #[ignore = "asks a model; needs `claude` installed and signed in"]
    fn live_claude_command_answers() {
        let claude = find_claude().expect("claude is installed");
        let mut pieces = 0;
        let reply = ask_claude_cli(
            &claude,
            DEFAULT_MODEL,
            "Reply with the word yes.",
            &mut |_| pieces += 1,
        )
        .unwrap();
        assert!(reply.to_lowercase().contains("yes"), "{reply}");
        assert!(pieces > 0);
    }
}
