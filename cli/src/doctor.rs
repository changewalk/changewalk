//! `changewalk doctor`: checks that what a review needs is in place — git,
//! the repositories and their host, a login the host accepts, the editor
//! and its changewalk integration, and a model for the reading order — and
//! names the command that fixes each thing that is not.
//!
//! The work is in two layers. [`run`] gathers facts by running commands and
//! asking hosts; the functions it hands them to decide what they mean and
//! touch nothing, so the decisions are tested without a network or an
//! editor. Onboarding runs the same checks after its two questions.

use crate::config::{Config, EXTENSION_ID, Ide};
use crate::forge::{self, Forge, Project};
use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    process::Command,
};

/// How a check came out. Only `Fail` makes `changewalk doctor` exit
/// non-zero; `Warn` is for what changewalk works without.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Pass,
    Warn,
    Fail,
    Skip,
}

impl Status {
    fn mark(self) -> &'static str {
        match self {
            Status::Pass => "✓",
            Status::Warn => "!",
            Status::Fail => "✗",
            Status::Skip => "–",
        }
    }
}

/// One line of the report, and the command that fixes it when it is not
/// a pass.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub status: Status,
    pub label: &'static str,
    pub detail: String,
    pub fix: Option<String>,
}

impl Check {
    fn new(status: Status, label: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            label,
            detail: detail.into(),
            fix: None,
        }
    }

    fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }
}

/// Something missing that onboarding can put right there and then.
#[derive(Clone, Debug, PartialEq)]
pub enum Offer {
    /// `cli --install-extension source`: quick, and undone as easily.
    InstallExtension {
        ide: Ide,
        cli: PathBuf,
        source: String,
    },
    /// Builds and installs the patched Zed: ten minutes or more, so only
    /// on a clear yes.
    BuildZed { script: PathBuf },
}

#[derive(Debug, Default)]
pub struct Report {
    pub checks: Vec<Check>,
    pub offers: Vec<Offer>,
}

impl Report {
    /// Whether a required check failed.
    pub fn failed(&self) -> bool {
        self.checks.iter().any(|check| check.status == Status::Fail)
    }

    pub fn render(&self) -> String {
        let width = self
            .checks
            .iter()
            .map(|check| check.label.chars().count())
            .max()
            .unwrap_or(0);
        let mut text = String::new();
        for check in &self.checks {
            let _ = writeln!(
                text,
                "{} {:width$}  {}",
                check.status.mark(),
                check.label,
                check.detail
            );
            if let Some(fix) = &check.fix {
                let _ = writeln!(text, "  {:width$}  fix: {fix}", "");
            }
        }
        text
    }
}

/// What the checks run against.
pub struct Setup {
    pub config: Config,
    /// Whether the configuration was saved by onboarding, rather than
    /// assumed.
    pub saved: bool,
    pub app: PathBuf,
    pub repos: Vec<PathBuf>,
}

/// `changewalk doctor`: prints the report and exits non-zero when a
/// required check failed.
pub fn main(repos: Vec<PathBuf>, app: Option<PathBuf>) -> anyhow::Result<()> {
    let saved = Config::load();
    let config = saved.clone().unwrap_or_default();
    let setup = Setup {
        app: app.unwrap_or_else(|| config.app()),
        saved: saved.is_some(),
        config,
        repos: crate::requested_repos(repos)?,
    };
    let report = run(&setup);
    print!("{}", report.render());
    if report.failed() {
        std::process::exit(1);
    }
    Ok(())
}

/// Gathers the facts and decides each check.
pub fn run(setup: &Setup) -> Report {
    let mut report = Report::default();
    let checks = &mut report.checks;
    checks.push(config_check(
        setup.saved,
        &setup.config,
        Config::path().as_deref(),
    ));
    checks.push(git_check(git_version()));

    let mut hosts: Vec<(Forge, String)> = Vec::new();
    for repo in &setup.repos {
        let facts = repo_facts(repo, setup.config.forge);
        if let Some(found) = &facts.host {
            let key = (found.forge, found.host.clone());
            if !hosts.contains(&key) {
                hosts.push(key);
            }
        }
        checks.push(repo_check(repo, &facts));
    }
    if hosts.is_empty() {
        checks.push(
            Check::new(Status::Skip, "login", "no repository named a host to check")
                .fix("changewalk doctor <path to a clone>"),
        );
    }
    for (forge, host) in &hosts {
        let (source, token) = find_token(*forge, host);
        let reply = token.map(|token| ask_who(*forge, host, &token));
        checks.push(auth_check(*forge, host, &source, reply));
    }

    let editor = editor_facts(setup.config.ide, &setup.app);
    let (editor_checks, offers) =
        editor_checks(setup.config.ide, &setup.app, &editor, build_script());
    checks.extend(editor_checks);
    report.offers = offers;

    report.checks.push(model_check(&model_facts()));
    report
}

// The decisions.

fn config_check(saved: bool, config: &Config, path: Option<&Path>) -> Check {
    let chosen = format!("{}, {}", config.forge.name(), config.ide.name());
    match (saved, path) {
        (true, Some(path)) => Check::new(
            Status::Pass,
            "config",
            format!("{chosen} ({})", path.display()),
        ),
        (true, None) => Check::new(Status::Pass, "config", chosen),
        (false, _) => Check::new(
            Status::Warn,
            "config",
            format!("not set up; assuming {chosen}"),
        )
        .fix("changewalk --onboard"),
    }
}

fn git_check(version: Option<String>) -> Check {
    match version {
        Some(version) => Check::new(Status::Pass, "git", version),
        None => Check::new(Status::Fail, "git", "git is not on the PATH").fix(
            if cfg!(target_os = "macos") {
                "xcode-select --install"
            } else {
                "install git with your package manager"
            },
        ),
    }
}

/// What was found about one repository, each step only when the one
/// before it held.
#[derive(Debug, Default, PartialEq)]
pub struct RepoFacts {
    pub exists: bool,
    pub is_git: bool,
    pub origin: Option<String>,
    pub host: Option<FoundHost>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FoundHost {
    pub forge: Forge,
    pub host: String,
    /// The host does not name itself, so the configured one was assumed.
    pub assumed: bool,
}

fn repo_check(repo: &Path, facts: &RepoFacts) -> Check {
    let shown = repo.display();
    if !facts.exists {
        return Check::new(Status::Fail, "repo", format!("{shown} does not exist"))
            .fix("export CHANGEWALK_REPOS=<path to a clone>:<another>");
    }
    if !facts.is_git {
        return Check::new(Status::Fail, "repo", format!("{shown} is not a git clone"))
            .fix(format!("git clone <url> {shown}"));
    }
    let Some(origin) = &facts.origin else {
        return Check::new(
            Status::Fail,
            "repo",
            format!("{shown} has no origin remote"),
        )
        .fix(format!("git -C {shown} remote add origin <url>"));
    };
    let Some(found) = &facts.host else {
        return Check::new(
            Status::Fail,
            "repo",
            format!("{shown}: origin {origin} does not name a host and project"),
        )
        .fix(format!("git -C {shown} remote set-url origin <url>"));
    };
    let detail = format!("{shown} → {} ({})", found.host, found.forge.name());
    if found.assumed {
        Check::new(
            Status::Pass,
            "repo",
            format!("{detail}, assumed from the saved config"),
        )
    } else {
        Check::new(Status::Pass, "repo", detail)
    }
}

/// Where the token for a host came from.
#[derive(Clone, Debug, PartialEq)]
pub enum TokenSource {
    Env(&'static str),
    Cli,
    Missing { cli_installed: bool },
}

/// How the host answered `GET /user`.
#[derive(Clone, Debug, PartialEq)]
pub enum UserReply {
    SignedIn(String),
    Refused(u16),
    Unreachable(String),
}

fn auth_check(forge: Forge, host: &str, source: &TokenSource, reply: Option<UserReply>) -> Check {
    let cli = forge.cli();
    let login = format!("{cli} auth login --hostname {host}");
    match (source, reply) {
        (
            TokenSource::Missing {
                cli_installed: false,
            },
            _,
        ) => Check::new(
            Status::Fail,
            "login",
            format!(
                "no {} token for {host}, and {cli} is not installed",
                forge.name()
            ),
        )
        .fix(format!("brew install {cli} && {login}")),
        (
            TokenSource::Missing {
                cli_installed: true,
            },
            _,
        )
        | (_, None) => Check::new(
            Status::Fail,
            "login",
            format!(
                "no {} token for {host} in the environment or {cli}",
                forge.name()
            ),
        )
        .fix(login),
        (_, Some(UserReply::SignedIn(name))) => {
            let from = match source {
                TokenSource::Env(var) => format!(" (token from {var})"),
                _ => String::new(),
            };
            Check::new(
                Status::Pass,
                "login",
                format!("{host}: signed in as {name}{from}"),
            )
        }
        (TokenSource::Env(var), Some(UserReply::Refused(code))) => Check::new(
            Status::Fail,
            "login",
            format!("{host}: the token in {var} was refused (HTTP {code})"),
        )
        .fix(format!("unset {var} && {login}")),
        (_, Some(UserReply::Refused(code))) => Check::new(
            Status::Fail,
            "login",
            format!("{host}: token refused (HTTP {code})"),
        )
        .fix(login),
        (_, Some(UserReply::Unreachable(why))) => Check::new(
            Status::Fail,
            "login",
            format!("{host}: could not ask who the token belongs to: {why}"),
        )
        .fix(format!(
            "curl -sI https://{host} (check the network or VPN)"
        )),
    }
}

/// What was found about the editor.
#[derive(Debug, Default, PartialEq)]
pub struct EditorFacts {
    pub app_exists: bool,
    /// Zed: whether the app is changewalk's build (answers
    /// `zed-changewalk://` review URLs), or None when it could not be told.
    pub review_handler: Option<bool>,
    /// VS Code and Cursor: the editor's command, if it has one.
    pub cli: Option<PathBuf>,
    /// Whether the extension is installed, or None when it could not be
    /// asked.
    pub extension_installed: Option<bool>,
    /// A packaged extension to install from, when one is at hand.
    pub vsix: Option<PathBuf>,
}

fn editor_checks(
    ide: Ide,
    app: &Path,
    facts: &EditorFacts,
    build_script: Option<PathBuf>,
) -> (Vec<Check>, Vec<Offer>) {
    let mut checks = Vec::new();
    let mut offers = Vec::new();
    let build_zed = || {
        build_script.as_ref().map_or(
            "script/build-zed.sh, in a changewalk checkout".into(),
            |path| path.display().to_string(),
        )
    };
    // TODO(job 4): point at the released Zed app once there is one.
    if !facts.app_exists {
        let fix = match ide {
            Ide::Zed => build_zed(),
            Ide::VsCode => "brew install --cask visual-studio-code".into(),
            Ide::Cursor => "brew install --cask cursor".into(),
        };
        checks.push(
            Check::new(
                Status::Fail,
                "editor",
                format!("{} not found at {}", ide.name(), app.display()),
            )
            .fix(format!("{fix} (or pass --app <path>)")),
        );
        if ide == Ide::Zed
            && let Some(script) = build_script
        {
            offers.push(Offer::BuildZed { script });
        }
        return (checks, offers);
    }
    checks.push(Check::new(
        Status::Pass,
        "editor",
        format!("{} at {}", ide.name(), app.display()),
    ));

    match ide {
        Ide::Zed => checks.push(match facts.review_handler {
            Some(true) => {
                Check::new(Status::Pass, "Zed build", "the changewalk build (zed-changewalk://)")
            }
            Some(false) => {
                if let Some(script) = build_script.clone() {
                    offers.push(Offer::BuildZed { script });
                }
                Check::new(
                    Status::Fail,
                    "Zed build",
                    "a stock Zed, not the changewalk build; build the patched one (about 10 minutes)",
                )
                .fix(build_zed())
            }
            None => Check::new(
                Status::Warn,
                "Zed build",
                "could not tell whether this Zed is the patched build",
            )
            .fix(build_zed()),
        }),
        Ide::VsCode | Ide::Cursor => {
            let Some(cli) = &facts.cli else {
                checks.push(Check::new(
                    Status::Skip,
                    "extension",
                    format!("no `{}` command to ask which extensions are installed", editor_command(ide)),
                ));
                return (checks, offers);
            };
            let source = facts.vsix.as_ref().map_or_else(
                // TODO(job 4): the published ID, once the extension is on
                // the marketplace and Open VSX.
                || EXTENSION_ID.to_string(),
                |vsix| vsix.display().to_string(),
            );
            let install = format!("\"{}\" --install-extension {source}", cli.display());
            checks.push(match facts.extension_installed {
                Some(true) => Check::new(
                    Status::Pass,
                    "extension",
                    format!("{EXTENSION_ID} is installed"),
                ),
                Some(false) => {
                    offers.push(Offer::InstallExtension {
                        ide,
                        cli: cli.clone(),
                        source,
                    });
                    Check::new(
                        Status::Fail,
                        "extension",
                        format!("{EXTENSION_ID} is not installed in {}", ide.name()),
                    )
                    .fix(install)
                }
                None => Check::new(
                    Status::Warn,
                    "extension",
                    format!("could not list {}'s extensions", ide.name()),
                )
                .fix(install),
            });
        }
    }
    (checks, offers)
}

/// How the Anthropic API answered the key.
#[derive(Clone, Debug, PartialEq)]
pub enum KeyReply {
    Accepted,
    Refused(u16),
    Unreachable(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClaudeState {
    SignedIn,
    SignedOut,
    Unknown,
}

#[derive(Debug, Default, PartialEq)]
pub struct ModelFacts {
    /// Set when `ANTHROPIC_API_KEY` is.
    pub api_key: Option<KeyReply>,
    pub claude: Option<(PathBuf, ClaudeState)>,
}

/// The model is optional, so this check warns rather than fails. The key
/// is judged alone when it is set, since it is then used even if `claude`
/// would work.
fn model_check(facts: &ModelFacts) -> Check {
    const OFF: &str = "reading order and notes are off";
    if let Some(reply) = &facts.api_key {
        return match reply {
            KeyReply::Accepted => {
                Check::new(Status::Pass, "model", "ANTHROPIC_API_KEY is accepted")
            }
            KeyReply::Refused(code) => Check::new(
                Status::Warn,
                "model",
                format!("ANTHROPIC_API_KEY was refused (HTTP {code}); {OFF}"),
            )
            .fix("export ANTHROPIC_API_KEY=<a valid key>, or unset it to use `claude`"),
            KeyReply::Unreachable(why) => Check::new(
                Status::Warn,
                "model",
                format!("could not reach the Anthropic API: {why}"),
            ),
        };
    }
    match &facts.claude {
        Some((path, ClaudeState::SignedIn)) => Check::new(
            Status::Pass,
            "model",
            format!("`claude` is signed in ({})", path.display()),
        ),
        Some((_, ClaudeState::SignedOut)) => Check::new(
            Status::Warn,
            "model",
            format!("`claude` is not signed in; {OFF}"),
        )
        .fix("claude auth login"),
        Some((_, ClaudeState::Unknown)) => Check::new(
            Status::Warn,
            "model",
            "could not tell whether `claude` is signed in",
        )
        .fix("claude auth login"),
        None => Check::new(
            Status::Warn,
            "model",
            format!("no ANTHROPIC_API_KEY and no `claude` command; {OFF}"),
        )
        .fix("export ANTHROPIC_API_KEY=<key>, or install Claude Code and run `claude auth login`"),
    }
}

// Reading what commands print, kept apart so it is tested.

fn lists_extension(listed: &str) -> bool {
    listed
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case(EXTENSION_ID))
}

/// `claude auth status` prints JSON with `loggedIn`; anything else, as an
/// older `claude` might print, cannot be told.
fn claude_state(status: &str) -> ClaudeState {
    match serde_json::from_str::<serde_json::Value>(status)
        .ok()
        .and_then(|value| value.get("loggedIn")?.as_bool())
    {
        Some(true) => ClaudeState::SignedIn,
        Some(false) => ClaudeState::SignedOut,
        None => ClaudeState::Unknown,
    }
}

/// The editor's own command, as a shell would know it.
fn editor_command(ide: Ide) -> &'static str {
    match ide {
        Ide::Cursor => "cursor",
        Ide::Zed | Ide::VsCode => "code",
    }
}

/// Where the editor's command may be: inside the app bundle first, as it
/// is there even when the shell command was never installed, then on the
/// PATH.
fn editor_cli_candidates(ide: Ide, app: &Path, path_var: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    let name = editor_command(ide);
    let mut candidates = vec![app.join("Contents/Resources/app/bin").join(name)];
    if let Some(path_var) = path_var {
        candidates.extend(std::env::split_paths(path_var).map(|dir| dir.join(name)));
    }
    candidates
}

/// Folders a packaged extension may be in: beside the `changewalk`
/// binary, where a release puts it, and the extension's folder in the
/// checkout this binary was built from.
// TODO(job 4): match where the release and the Homebrew formula put the
// `.vsix`.
fn vsix_dirs(exe: Option<&Path>, manifest_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(bin) = exe.and_then(Path::parent) {
        dirs.push(bin.to_path_buf());
        dirs.push(bin.join("../share/changewalk"));
    }
    dirs.push(manifest_dir.join("../editors/vscode"));
    dirs
}

/// The newest-named `changewalk*.vsix` in the first folder that has one.
fn newest_vsix(names: &[String]) -> Option<&String> {
    names
        .iter()
        .filter(|name| name.starts_with("changewalk") && name.ends_with(".vsix"))
        .max()
}

// The shell-out layer.

fn git_version() -> Option<String> {
    let output = Command::new("git").arg("--version").output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn repo_facts(repo: &Path, fallback: Forge) -> RepoFacts {
    let mut facts = RepoFacts {
        exists: repo.exists(),
        ..RepoFacts::default()
    };
    if !facts.exists {
        return facts;
    }
    facts.is_git = forge::git(repo, &["rev-parse", "--git-dir"]).is_ok();
    if !facts.is_git {
        return facts;
    }
    facts.origin = forge::git(repo, &["remote", "get-url", "origin"]).ok();
    if facts.origin.is_none() {
        return facts;
    }
    // A host that names itself gives the same forge whatever the fallback.
    let other = Forge::ALL
        .into_iter()
        .find(|forge| *forge != fallback)
        .unwrap_or(fallback);
    if let (Ok(project), Ok(probe)) = (
        Project::discover(repo, fallback),
        Project::discover(repo, other),
    ) {
        facts.host = Some(FoundHost {
            assumed: project.forge != probe.forge,
            forge: project.forge,
            host: project.host,
        });
    }
    facts
}

/// The token the rest of changewalk would use: the environment first, then
/// what the host's command holds.
fn find_token(forge: Forge, host: &str) -> (TokenSource, Option<String>) {
    let (vars, args): (&[&'static str], Vec<&str>) = match forge {
        Forge::Gitlab => (
            &["GITLAB_TOKEN"],
            vec!["config", "get", "token", "--host", host],
        ),
        Forge::Github => (
            &["GITHUB_TOKEN", "GH_TOKEN"],
            vec!["auth", "token", "--hostname", host],
        ),
    };
    for var in vars {
        if let Ok(token) = std::env::var(var)
            && !token.trim().is_empty()
        {
            return (TokenSource::Env(var), Some(token.trim().to_string()));
        }
    }
    match Command::new(forge.cli()).args(&args).output() {
        Err(_) => (
            TokenSource::Missing {
                cli_installed: false,
            },
            None,
        ),
        Ok(output) => {
            let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if output.status.success() && !token.is_empty() {
                (TokenSource::Cli, Some(token))
            } else {
                (
                    TokenSource::Missing {
                        cli_installed: true,
                    },
                    None,
                )
            }
        }
    }
}

/// `GET /user` on the host, which any valid token may call.
fn ask_who(forge: Forge, host: &str, token: &str) -> UserReply {
    let request = match forge {
        Forge::Gitlab => forge::agent()
            .get(&format!("https://{host}/api/v4/user"))
            .set("PRIVATE-TOKEN", token),
        Forge::Github => {
            let root = if host.eq_ignore_ascii_case("github.com") {
                "https://api.github.com".to_string()
            } else {
                format!("https://{host}/api/v3")
            };
            forge::agent()
                .get(&format!("{root}/user"))
                .set("Authorization", &format!("Bearer {token}"))
                .set("Accept", "application/vnd.github+json")
        }
    };
    match request.call() {
        Ok(response) => {
            let user: serde_json::Value = response.into_json().unwrap_or_default();
            let name = user
                .get("username")
                .or_else(|| user.get("login"))
                .and_then(|name| name.as_str())
                .unwrap_or("someone");
            UserReply::SignedIn(name.to_string())
        }
        Err(ureq::Error::Status(code @ (401 | 403), _)) => UserReply::Refused(code),
        Err(error) => UserReply::Unreachable(forge::describe(forge, host, &error)),
    }
}

fn editor_facts(ide: Ide, app: &Path) -> EditorFacts {
    let mut facts = EditorFacts {
        app_exists: app.exists(),
        ..EditorFacts::default()
    };
    if !facts.app_exists {
        return facts;
    }
    match ide {
        Ide::Zed => facts.review_handler = zed_answers_review_urls(app),
        Ide::VsCode | Ide::Cursor => {
            facts.cli = editor_cli_candidates(ide, app, std::env::var_os("PATH").as_deref())
                .into_iter()
                .find(|path| path.is_file());
            if let Some(cli) = &facts.cli {
                facts.extension_installed = Command::new(cli)
                    .arg("--list-extensions")
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .map(|output| lists_extension(&String::from_utf8_lossy(&output.stdout)));
            }
            facts.vsix = find_vsix();
        }
    }
    facts
}

/// Whether the Zed binary is changewalk's build: it carries the
/// `zed-changewalk` URL scheme that patch 0015 registers and a stock Zed
/// lacks.
// TODO(job 1/4): a versioned marker in the bundle (say a
// `Contents/Resources/changewalk.json` with the hand-off version, written
// by build-zed.sh) would be cheaper and could say whether this build reads
// the CLI's hand-off version, not only whether it is the changewalk build.
fn zed_answers_review_urls(app: &Path) -> Option<bool> {
    let binary = app.join("Contents/MacOS/zed");
    if !binary.is_file() {
        return None;
    }
    // grep reads the 300 MB binary far faster than a byte loop would.
    let status = Command::new("grep")
        .args(["-q", "-a", "-F", "zed-changewalk"])
        .arg(&binary)
        .status()
        .ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

fn find_vsix() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    vsix_dirs(exe.as_deref(), Path::new(env!("CARGO_MANIFEST_DIR")))
        .into_iter()
        .find_map(|dir| {
            let names: Vec<String> = std::fs::read_dir(&dir)
                .ok()?
                .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                .collect();
            newest_vsix(&names).map(|name| dir.join(name))
        })
}

/// The script that builds the patched Zed, when this binary was built from
/// a checkout that still has it.
fn build_script() -> Option<PathBuf> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../script/build-zed.sh");
    script.canonicalize().ok().filter(|path| path.is_file())
}

fn model_facts() -> ModelFacts {
    let api_key = std::env::var("ANTHROPIC_API_KEY")
        .ok()
        .filter(|key| !key.is_empty())
        .map(|key| ask_models(&key));
    // Find `claude` exactly as the engine does, so the doctor agrees with
    // what a review would actually reach (PATH plus the usual bin dirs).
    let claude = crate::model::find_claude();
    // `claude auth status` reads the saved sign-in and spends no tokens.
    let claude = claude.map(|path| {
        let state = Command::new(&path)
            .args(["auth", "status", "--json"])
            .output()
            .map_or(ClaudeState::Unknown, |output| {
                claude_state(&String::from_utf8_lossy(&output.stdout))
            });
        (path, state)
    });
    ModelFacts { api_key, claude }
}

/// `GET /v1/models`, which checks the key without spending a model call.
fn ask_models(key: &str) -> KeyReply {
    match forge::agent()
        .get("https://api.anthropic.com/v1/models")
        .set("x-api-key", key)
        .set("anthropic-version", "2023-06-01")
        .call()
    {
        Ok(_) => KeyReply::Accepted,
        Err(ureq::Error::Status(code @ (401 | 403), _)) => KeyReply::Refused(code),
        Err(error) => KeyReply::Unreachable(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(forge: Forge, host: &str, assumed: bool) -> RepoFacts {
        RepoFacts {
            exists: true,
            is_git: true,
            origin: Some(format!("git@{host}:group/project.git")),
            host: Some(FoundHost {
                forge,
                host: host.into(),
                assumed,
            }),
        }
    }

    /// Every check that is not a pass or a skip says how to fix it.
    fn assert_fixable(check: &Check) {
        if matches!(check.status, Status::Fail | Status::Warn) {
            assert!(check.fix.is_some(), "{check:?} has no fix");
        }
    }

    #[test]
    fn a_repository_fails_at_the_first_missing_step() {
        let repo = Path::new("/src/project");
        let missing = repo_check(repo, &RepoFacts::default());
        assert_eq!(missing.status, Status::Fail);
        assert!(missing.detail.contains("does not exist"), "{missing:?}");

        let plain = repo_check(
            repo,
            &RepoFacts {
                exists: true,
                ..RepoFacts::default()
            },
        );
        assert!(plain.detail.contains("not a git clone"), "{plain:?}");

        let no_origin = repo_check(
            repo,
            &RepoFacts {
                exists: true,
                is_git: true,
                ..RepoFacts::default()
            },
        );
        assert_eq!(
            no_origin.fix.as_deref(),
            Some("git -C /src/project remote add origin <url>")
        );

        let odd = repo_check(
            repo,
            &RepoFacts {
                exists: true,
                is_git: true,
                origin: Some("not a url".into()),
                host: None,
            },
        );
        assert_eq!(odd.status, Status::Fail);
        for check in [missing, plain, no_origin, odd] {
            assert_fixable(&check);
        }

        let named = repo_check(repo, &found(Forge::Github, "github.com", false));
        assert_eq!(named.status, Status::Pass);
        assert_eq!(named.detail, "/src/project → github.com (GitHub)");
        let assumed = repo_check(repo, &found(Forge::Gitlab, "git.example.com", true));
        assert_eq!(assumed.status, Status::Pass);
        assert!(assumed.detail.contains("assumed"), "{assumed:?}");
    }

    #[test]
    fn a_login_is_judged_by_what_the_host_says() {
        let check = |source: TokenSource, reply: Option<UserReply>| {
            let check = auth_check(Forge::Gitlab, "gitlab.example.com", &source, reply);
            assert_fixable(&check);
            check
        };
        let ok = check(TokenSource::Cli, Some(UserReply::SignedIn("ada".into())));
        assert_eq!(ok.status, Status::Pass);
        assert_eq!(ok.detail, "gitlab.example.com: signed in as ada");
        let from_env = check(
            TokenSource::Env("GITLAB_TOKEN"),
            Some(UserReply::SignedIn("ada".into())),
        );
        assert!(from_env.detail.ends_with("(token from GITLAB_TOKEN)"));

        let refused = check(TokenSource::Cli, Some(UserReply::Refused(401)));
        assert_eq!(refused.status, Status::Fail);
        assert!(refused.detail.contains("token refused"), "{refused:?}");
        assert_eq!(
            refused.fix.as_deref(),
            Some("glab auth login --hostname gitlab.example.com")
        );
        // A refused token from the environment would shadow a new login,
        // so the fix clears it first.
        let env_refused = check(
            TokenSource::Env("GITLAB_TOKEN"),
            Some(UserReply::Refused(401)),
        );
        assert_eq!(
            env_refused.fix.as_deref(),
            Some("unset GITLAB_TOKEN && glab auth login --hostname gitlab.example.com")
        );

        let none = check(
            TokenSource::Missing {
                cli_installed: true,
            },
            None,
        );
        assert_eq!(none.status, Status::Fail);
        assert_eq!(
            none.fix.as_deref(),
            Some("glab auth login --hostname gitlab.example.com")
        );
        let no_cli = check(
            TokenSource::Missing {
                cli_installed: false,
            },
            None,
        );
        assert!(no_cli.fix.unwrap().starts_with("brew install glab && "));

        let offline = check(TokenSource::Cli, Some(UserReply::Unreachable("Dns".into())));
        assert_eq!(offline.status, Status::Fail);

        let github = auth_check(
            Forge::Github,
            "github.com",
            &TokenSource::Cli,
            Some(UserReply::Refused(401)),
        );
        assert_eq!(
            github.fix.as_deref(),
            Some("gh auth login --hostname github.com")
        );
    }

    #[test]
    fn a_stock_zed_fails_and_offers_the_build() {
        let app = Path::new("/Applications/Zed.app");
        let script = Some(PathBuf::from("/src/changewalk/script/build-zed.sh"));
        let present = |handler| EditorFacts {
            app_exists: true,
            review_handler: handler,
            ..EditorFacts::default()
        };

        let (checks, offers) = editor_checks(Ide::Zed, app, &present(Some(true)), script.clone());
        assert!(checks.iter().all(|check| check.status == Status::Pass));
        assert!(offers.is_empty());

        let (checks, offers) = editor_checks(Ide::Zed, app, &present(Some(false)), script.clone());
        assert_eq!(checks[1].status, Status::Fail);
        assert_eq!(
            checks[1].fix.as_deref(),
            Some("/src/changewalk/script/build-zed.sh")
        );
        assert_eq!(
            offers,
            [Offer::BuildZed {
                script: script.clone().unwrap()
            }]
        );

        // Without a checkout there is nothing to run, but still a fix.
        let (checks, offers) = editor_checks(Ide::Zed, app, &present(Some(false)), None);
        assert!(checks[1].fix.as_deref().unwrap().contains("build-zed.sh"));
        assert!(offers.is_empty());

        let (checks, _) = editor_checks(Ide::Zed, app, &present(None), None);
        assert_eq!(checks[1].status, Status::Warn);

        let (checks, offers) = editor_checks(Ide::Zed, app, &EditorFacts::default(), script);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, Status::Fail);
        assert!(checks[0].fix.as_deref().unwrap().contains("--app"));
        assert_eq!(offers.len(), 1);
    }

    #[test]
    fn a_missing_extension_fails_and_offers_the_install() {
        let app = Path::new("/Applications/Cursor.app");
        let cli = PathBuf::from("/Applications/Cursor.app/Contents/Resources/app/bin/cursor");
        let facts = |installed, vsix: Option<&str>| EditorFacts {
            app_exists: true,
            cli: Some(cli.clone()),
            extension_installed: installed,
            vsix: vsix.map(PathBuf::from),
            ..EditorFacts::default()
        };

        let (checks, offers) = editor_checks(Ide::Cursor, app, &facts(Some(true), None), None);
        assert_eq!(checks[1].status, Status::Pass);
        assert!(offers.is_empty());

        let (checks, offers) = editor_checks(
            Ide::Cursor,
            app,
            &facts(Some(false), Some("/dist/changewalk-0.2.0.vsix")),
            None,
        );
        assert_eq!(checks[1].status, Status::Fail);
        assert_eq!(
            checks[1].fix.as_deref(),
            Some(
                "\"/Applications/Cursor.app/Contents/Resources/app/bin/cursor\" --install-extension /dist/changewalk-0.2.0.vsix"
            )
        );
        assert_eq!(
            offers,
            [Offer::InstallExtension {
                ide: Ide::Cursor,
                cli: cli.clone(),
                source: "/dist/changewalk-0.2.0.vsix".into()
            }]
        );

        // No package at hand: install by its ID.
        let (_, offers) = editor_checks(Ide::Cursor, app, &facts(Some(false), None), None);
        assert!(
            matches!(&offers[0], Offer::InstallExtension { source, .. } if source == EXTENSION_ID)
        );

        let no_cli = EditorFacts {
            app_exists: true,
            ..EditorFacts::default()
        };
        let (checks, _) = editor_checks(Ide::VsCode, app, &no_cli, None);
        assert_eq!(checks[1].status, Status::Skip);
    }

    #[test]
    fn the_model_is_optional_and_the_key_wins() {
        let claude = Some((PathBuf::from("/bin/claude"), ClaudeState::SignedIn));
        let check = |facts: ModelFacts| {
            let check = model_check(&facts);
            assert_ne!(check.status, Status::Fail, "{check:?}");
            assert_fixable(&check);
            check
        };
        assert_eq!(
            check(ModelFacts {
                api_key: Some(KeyReply::Accepted),
                claude: None
            })
            .status,
            Status::Pass
        );
        // A refused key is used before `claude`, so it is what is reported.
        let refused = check(ModelFacts {
            api_key: Some(KeyReply::Refused(401)),
            claude: claude.clone(),
        });
        assert_eq!(refused.status, Status::Warn);
        assert!(refused.detail.contains("refused"), "{refused:?}");

        assert_eq!(
            check(ModelFacts {
                api_key: None,
                claude
            })
            .status,
            Status::Pass
        );
        let signed_out = check(ModelFacts {
            api_key: None,
            claude: Some((PathBuf::from("/bin/claude"), ClaudeState::SignedOut)),
        });
        assert_eq!(signed_out.fix.as_deref(), Some("claude auth login"));
        let neither = check(ModelFacts::default());
        assert_eq!(neither.status, Status::Warn);
        assert!(neither.detail.contains("reading order and notes are off"));
    }

    #[test]
    fn command_output_is_read_as_expected() {
        assert!(lists_extension("ms-python.python\nchangewalk.changewalk\n"));
        assert!(lists_extension("Changewalk.Changewalk"));
        assert!(!lists_extension("changewalk.changewalk-other\n"));
        assert!(!lists_extension(""));

        assert_eq!(
            claude_state(r#"{"loggedIn": true, "authMethod": "claude.ai"}"#),
            ClaudeState::SignedIn
        );
        assert_eq!(
            claude_state(r#"{"loggedIn": false}"#),
            ClaudeState::SignedOut
        );
        assert_eq!(claude_state("Logged in as someone"), ClaudeState::Unknown);
        assert_eq!(claude_state(""), ClaudeState::Unknown);
    }

    #[test]
    fn the_editor_command_is_looked_for_in_the_bundle_first() {
        let path = std::env::join_paths(["/usr/local/bin", "/opt/bin"]).unwrap();
        let candidates = editor_cli_candidates(
            Ide::VsCode,
            Path::new("/Applications/Visual Studio Code.app"),
            Some(&path),
        );
        assert_eq!(
            candidates,
            [
                PathBuf::from(
                    "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"
                ),
                PathBuf::from("/usr/local/bin/code"),
                PathBuf::from("/opt/bin/code"),
            ]
        );
        let cursor =
            editor_cli_candidates(Ide::Cursor, Path::new("/Applications/Cursor.app"), None);
        assert_eq!(
            cursor,
            [PathBuf::from(
                "/Applications/Cursor.app/Contents/Resources/app/bin/cursor"
            )]
        );
    }

    #[test]
    fn a_packaged_extension_is_found_beside_the_binary_or_in_the_checkout() {
        let dirs = vsix_dirs(
            Some(Path::new("/opt/homebrew/bin/changewalk")),
            Path::new("/src/cli"),
        );
        assert_eq!(
            dirs,
            [
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/opt/homebrew/bin/../share/changewalk"),
                PathBuf::from("/src/cli/../editors/vscode"),
            ]
        );
        let names = [
            "README.md",
            "changewalk-0.1.0.vsix",
            "changewalk-0.2.0.vsix",
            "other.vsix",
        ]
        .map(String::from);
        assert_eq!(
            newest_vsix(&names).map(String::as_str),
            Some("changewalk-0.2.0.vsix")
        );
        assert_eq!(newest_vsix(&names[..1]), None);
    }

    #[test]
    fn the_report_marks_each_check_and_fails_only_on_a_failure() {
        let mut report = Report {
            checks: vec![
                Check::new(Status::Pass, "git", "git version 2.47.0"),
                Check::new(Status::Warn, "model", "no model").fix("claude auth login"),
                Check::new(Status::Skip, "login", "no host"),
            ],
            offers: Vec::new(),
        };
        assert!(!report.failed());
        assert_eq!(
            report.render(),
            "✓ git    git version 2.47.0\n\
             ! model  no model\n\
             \x20        fix: claude auth login\n\
             – login  no host\n"
        );
        report
            .checks
            .push(Check::new(Status::Fail, "repo", "gone").fix("x"));
        assert!(report.failed());

        let unsaved = config_check(false, &Config::default(), None);
        assert_eq!(unsaved.status, Status::Warn);
        assert_eq!(unsaved.fix.as_deref(), Some("changewalk --onboard"));
        assert_eq!(git_check(None).status, Status::Fail);
        assert_fixable(&git_check(None));
    }
}
