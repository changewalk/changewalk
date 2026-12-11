//! How a model is asked: which model, the `claude` command line, the API
//! request, and how each one's streamed reply is read. Whoever asks does
//! the input and output; the rules are here, once.

use crate::{Error, Result, error};
use serde::Deserialize;
use serde_json::{Value, json};

/// The model every request uses unless `CHANGEWALK_MODEL`, or a more
/// specific variable, names another.
pub const DEFAULT_MODEL: &str = "claude-sonnet-5-5";
pub const MODEL_VAR: &str = "CHANGEWALK_MODEL";
pub const ORDER_MODEL_VAR: &str = "CHANGEWALK_ORDER_MODEL";
pub const NOTES_MODEL_VAR: &str = "CHANGEWALK_NOTES_MODEL";
pub const API_KEY_VAR: &str = "ANTHROPIC_API_KEY";

/// How long a model may write nothing before the request is given up.
/// Replies stream, so a long one is fine as long as it keeps coming.
pub const IDLE_SECS: u64 = 180;

pub const API_URL: &str = "https://api.anthropic.com/v1/messages";
pub const API_VERSION: &str = "2023-06-01";

/// The ways to turn thinking off, to try in turn: models differ, and say
/// `between_tools` when they want the second.
pub const THINKING: [&str; 2] = ["disabled", "between_tools"];

/// The model to use: `specific` (the value of a variable for one kind of
/// request) when set, else `general` (the value of `CHANGEWALK_MODEL`),
/// else [`DEFAULT_MODEL`].
pub fn model_from(specific: Option<&str>, general: Option<&str>) -> String {
    specific
        .or(general)
        .filter(|model| !model.trim().is_empty())
        .unwrap_or(DEFAULT_MODEL)
        .to_string()
}

/// Where the `claude` command is installed besides the PATH. An editor
/// started from the Dock has a short PATH, so these are looked in too.
pub fn usual_bin_dirs(home: Option<&str>) -> Vec<String> {
    let mut dirs = Vec::new();
    if let Some(home) = home {
        dirs.push(format!("{home}/.local/bin"));
        dirs.push(format!("{home}/.claude/local"));
    }
    dirs.push("/opt/homebrew/bin".to_string());
    dirs.push("/usr/local/bin".to_string());
    dirs
}

/// The arguments that make `claude` a plain model call: print mode, no
/// tools, no MCP servers, no skills, no saved session. The prompt goes on
/// stdin. Run it with [`CLAUDE_ENV`], in a directory with no project
/// instructions.
pub fn claude_args(model: &str) -> Vec<String> {
    [
        "--print",
        "--model",
        model,
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--tools",
        "",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--system-prompt",
        "Reply with what the message asks for and nothing else.",
    ]
    .iter()
    .map(|arg| arg.to_string())
    .collect()
}

/// Turns thinking off for [`claude_args`]: the replies are lists, and
/// thinking spends the token budget.
pub const CLAUDE_ENV: [(&str, &str); 1] = [("MAX_THINKING_TOKENS", "0")];

/// The body of one streamed request to the messages API.
pub fn api_body(model: &str, prompt: &str, thinking: &str) -> Value {
    json!({
        "model": model,
        "max_tokens": 16_000,
        "stream": true,
        "thinking": {"type": thinking},
        "messages": [{"role": "user", "content": prompt}],
    })
}

/// The text so far of `claude --output-format stream-json`, read a line at
/// a time.
#[derive(Default)]
pub struct ClaudeStream {
    text: String,
    /// The whole reply, from the closing line, for a `claude` that sent no
    /// pieces as it went.
    result: Option<String>,
}

impl ClaudeStream {
    /// Reads one line, handing any new text to `on_text`. True when the
    /// reply is complete; an error the command reports, or a reply cut
    /// short, is an error here.
    pub fn push(&mut self, line: &str, on_text: &mut dyn FnMut(&str)) -> Result<bool> {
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
                error(format!("claude reported an error: {message}"))
            }
            Line::Result {
                stop_reason,
                result,
                ..
            } => {
                if stop_reason.as_deref() == Some("max_tokens") {
                    return error("the model ran out of tokens before finishing the list");
                }
                if self.text.is_empty() && !result.is_empty() {
                    on_text(&result);
                }
                self.result = Some(result);
                if self.text().trim().is_empty() {
                    return error("the model replied with no text");
                }
                Ok(true)
            }
            Line::Other => Ok(false),
        }
    }

    pub fn text(&self) -> String {
        if self.text.is_empty() {
            self.result.clone().unwrap_or_default()
        } else {
            self.text.clone()
        }
    }
}

/// What to say when `claude` ended with no reply.
pub const CLAUDE_SILENT: &str =
    "claude gave no reply; run it in a terminal to check that it is signed in";

/// A failed `claude` run, said by its stderr when that says why: an
/// unknown flag on an old `claude`, say. With nothing on stderr, the
/// failure stands as it is.
pub fn claude_failure(failure: &str, stderr: &str) -> String {
    let Some(line) = first_meaningful_line(stderr) else {
        return failure.to_string();
    };
    let hint = if line.contains("unknown option") || line.contains("unknown argument") {
        "; `claude` may be too old for changewalk, run `claude update`"
    } else if line.to_ascii_lowercase().contains("login") {
        "; run `claude` and sign in"
    } else {
        ""
    };
    format!("claude failed: {line}{hint}")
}

/// The first line of `text` with something to say, cut to a status line.
fn first_meaningful_line(text: &str) -> Option<String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| line.chars().any(char::is_alphanumeric))?;
    Some(line.chars().take(200).collect())
}

/// What to say when the API refused a request, with the start of its body.
pub fn api_refusal(status: u16, body: &str) -> String {
    let body: String = body.chars().take(300).collect();
    format!("status {status}: {body}")
}

/// The text so far of the messages API's server-sent events.
#[derive(Default)]
pub struct ApiStream {
    text: String,
    stop_reason: Option<String>,
}

impl ApiStream {
    /// Reads one line of the event stream, handing any new text to
    /// `on_text`. True once the message is done.
    pub fn push(&mut self, line: &str, on_text: &mut dyn FnMut(&str)) -> Result<bool> {
        let Some(data) = line.strip_prefix("data:") else {
            return Ok(false);
        };
        let event: Value = serde_json::from_str(data.trim())
            .map_err(|_| Error("the model reply is not the expected JSON".into()))?;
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
                return error(format!("the model reported an error: {message}"));
            }
            _ => {}
        }
        Ok(false)
    }

    /// The whole reply, once the stream has ended.
    pub fn finish(&self) -> Result<String> {
        if self.stop_reason.as_deref() == Some("max_tokens") {
            return error("the model ran out of tokens before finishing the list");
        }
        if self.text.trim().is_empty() {
            return error("the model replied with no text");
        }
        Ok(self.text.clone())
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
        (pieces, error("no end"))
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
        assert!(failed.unwrap_err().0.contains("Not logged in"));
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
        let error = claude_failure(
            "the reply is not the expected JSON",
            "\n  error: unknown option '--tools'\n",
        );
        assert!(error.contains("unknown option '--tools'"), "{error}");
        assert!(error.contains("claude update"), "{error}");
        let error = claude_failure("x", "Please run /login first");
        assert!(error.contains("sign in"), "{error}");
        // Nothing on stderr: the failure's own reason stands.
        let error = claude_failure("the reply is not the expected JSON", " \n");
        assert!(error.contains("not the expected JSON"));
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
        assert!(error.0.contains("Overloaded"));
    }

    #[test]
    fn the_model_is_the_specific_one_then_the_general_one_then_the_default() {
        assert_eq!(model_from(Some("a"), Some("b")), "a");
        assert_eq!(model_from(None, Some("b")), "b");
        assert_eq!(model_from(None, Some(" ")), DEFAULT_MODEL);
        assert_eq!(model_from(None, None), DEFAULT_MODEL);
    }

    /// The usual install directories come after the PATH, so a `claude`
    /// the user put first on their PATH wins.
    #[test]
    fn claude_is_looked_for_in_the_usual_install_dirs_too() {
        let dirs = usual_bin_dirs(Some("/home/ada"));
        assert!(dirs.contains(&"/home/ada/.local/bin".to_string()));
        assert!(dirs.contains(&"/home/ada/.claude/local".to_string()));
        assert!(dirs.contains(&"/opt/homebrew/bin".to_string()));
    }
}
