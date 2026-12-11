//! How the CLI reaches a model, for the editors' reply and summary drafts:
//! it finds a key or the `claude` command, and asks. Which model, the
//! `claude` command line, the API request and the reading of each streamed
//! reply are the guide crate's, which the editors use for the reading order.

use anyhow::{Context as _, Result, anyhow};
use changewalk_guide::model::{self as rules, ApiStream, ClaudeStream};
use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

/// How long a model may write nothing before the request is given up.
const IDLE_TIMEOUT: Duration = Duration::from_secs(rules::IDLE_SECS);

/// Where the `claude` command is installed besides the PATH. An editor
/// started from the Dock runs changewalk with a short PATH, so these are
/// looked in too.
pub fn usual_bin_dirs() -> Vec<PathBuf> {
    let home = dirs::home_dir();
    let home = home.as_deref().and_then(Path::to_str);
    rules::usual_bin_dirs(home)
        .into_iter()
        .map(PathBuf::from)
        .collect()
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

/// The model to use: `CHANGEWALK_MODEL` when set, else the default.
pub fn model() -> String {
    rules::model_from(None, std::env::var(rules::MODEL_VAR).ok().as_deref())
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
        .args(rules::claude_args(model))
        .envs(rules::CLAUDE_ENV)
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
                Err(error) => break Err(anyhow!(error)),
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {
                child.kill().ok();
                break Err(anyhow!("asking {model} through claude: no reply in time"));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err(anyhow!(rules::CLAUDE_SILENT));
            }
        }
    };
    child.wait().ok();
    let stderr = errors.join().unwrap_or_default();
    result
        .map_err(|error| anyhow!(rules::claude_failure(&error.to_string(), &stderr)))
        .with_context(|| format!("asking {model} through claude"))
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
    let [first, other] = rules::THINKING;
    match ask_with_thinking(api_key, model, prompt, first, on_text) {
        Err(error) if error.to_string().contains(other) => {
            ask_with_thinking(api_key, model, prompt, other, on_text)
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
        .post(rules::API_URL)
        .set("x-api-key", api_key)
        .set("anthropic-version", rules::API_VERSION)
        .send_json(rules::api_body(model, prompt, thinking))
        .map_err(|error| match error {
            ureq::Error::Status(code, response) => {
                let body = response.into_string().unwrap_or_default();
                anyhow!("asking {model}: {}", rules::api_refusal(code, &body))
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

#[cfg(test)]
mod tests {
    use super::*;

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
            rules::DEFAULT_MODEL,
            "Reply with the word yes.",
            &mut |_| pieces += 1,
        )
        .unwrap();
        assert!(reply.to_lowercase().contains("yes"), "{reply}");
        assert!(pieces > 0);
    }
}
