//! The terminal list of merge requests.

use crate::config::Ide;
use crate::forge::{self, Forge, LastOpened, MergeRequest, Project, Role};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap},
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    process::Command,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

/// One step of a refresh, each carrying the project's whole list with more
/// of it filled in, so the screen can show what is known so far.
enum FetchStage {
    /// Titles, authors, and bases; cached details carried over where the
    /// merge request has not changed.
    Listed(Vec<MergeRequest>),
    /// Approvals and comment and line counts from GitLab.
    Detailed(Vec<MergeRequest>),
    /// Line counts retaken from the clone after a fetch.
    Counted(Vec<MergeRequest>),
    /// The user's own branches with no change on the host yet, read from
    /// the clone's worktrees. They come apart from the host's list, since
    /// neither waits on the other.
    Local(Vec<MergeRequest>),
    Done,
}

type FetchResult = (Project, Result<FetchStage>);

const NUMBER: Color = Color::Cyan;
const LOCAL: Color = Color::LightBlue;
const AUTHOR: Color = Color::Magenta;
const DRAFT: Color = Color::DarkGray;
const STACKED: Color = Color::Yellow;
const DIM: Color = Color::DarkGray;
const HEADING: Color = Color::Green;
const CODE: Color = Color::LightBlue;
const OPENED: Color = Color::LightGreen;
const APPROVED: Color = Color::Green;
const ADDED: Color = Color::Green;
const REMOVED: Color = Color::Red;

/// Heads the section of local branches. It is as long as the first column
/// is wide, as `Merge requests` is.
const LOCAL_HEADING: &str = "Local branches";
/// The first column: the selection mark, the stack guide, the number, and
/// the opened mark. The section headings are as long.
const NUMBER_WIDTH: u16 = 14;
const COLUMN_SPACING: u16 = 2;
/// A narrow window cuts the author column no shorter than this.
const AUTHOR_MIN: u16 = 8;
/// The title width that the author, comments, and approved columns give
/// way for.
const TITLE_COMFORT: u16 = 40;
/// Below this title width the base column and the time of day go too.
const TITLE_FLOOR: u16 = 30;
/// Marks the merge request most recently opened in Zed.
const OPENED_MARK: &str = "●";
/// Shown in place of a launch once the CLI on disk is not this process.
const STALE_BINARY: &str =
    "changewalk was updated while this list was open; press q and start it again";
/// Turns in the footer while a refresh runs; one frame per draw.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

struct Picker {
    items: Vec<MergeRequest>,
    selected: usize,
    description_scroll: u16,
    /// How far the description can scroll before its last line reaches the
    /// top, as measured at the last draw; the wrapped height depends on the
    /// terminal width, which only the draw knows.
    description_max_scroll: std::cell::Cell<u16>,
    title: String,
    status: String,
    pending_fetches: usize,
    default_branches: HashMap<PathBuf, String>,
    last_opened: Option<LastOpened>,
    projects: Vec<Project>,
    role: Role,
    /// The editor a review opens in, switchable from the help menu. Its name
    /// heads the hints and its scheme is handed the review on Enter.
    ide: Ide,
    /// The editor's app bundle, kept in step with `ide` when it is switched.
    app: PathBuf,
    /// The host to assume for a clone whose remote names neither, switchable
    /// from the help menu. Only a self-hosted remote is re-read when it
    /// changes; `gitlab.com` and `github.com` name themselves.
    forge_default: Forge,
    /// Which setting the help menu's switcher has focused: 0 host, 1 editor.
    help_row: usize,
    /// Fresh lists arrive here while a refresh is running.
    fetches: Option<Receiver<FetchResult>>,
    /// The launch in progress, which runs on its own thread because the
    /// fetch and checkout take a moment.
    launching: Option<Receiver<Result<String>>>,
    /// Says, a few seconds after a launch, that the editor never picked the
    /// review up.
    unacknowledged: Option<Receiver<String>>,
    /// What to repeat after each refresh, such as the repositories skipped.
    notice: Option<String>,
    /// Whether the key help is open over the description.
    show_help: bool,
    /// When the picker started, which paces the refresh spinner.
    started: Instant,
    /// The file this process runs from, to notice an update that replaced it.
    binary: Option<crate::launch::OwnBinary>,
}

/// Shows the list until the user quits. Enter opens the selected merge
/// request in the editor and keeps the list open; `r` fetches fresh lists
/// for `projects`. With nothing cached the first fetch runs at once, since
/// an empty list would say nothing. `config` holds the host and editor the
/// help menu can switch; `app` is the editor's bundle, with any `--app`
/// override already folded in. `notice` is said in the status after each
/// refresh.
#[allow(clippy::too_many_arguments)]
pub fn run(
    cached: Vec<MergeRequest>,
    projects: Vec<Project>,
    role: Role,
    default_branches: HashMap<PathBuf, String>,
    title: String,
    config: crate::config::Config,
    app: PathBuf,
    notice: Option<String>,
) -> Result<()> {
    let nothing_cached = cached.is_empty();
    let mut picker = Picker {
        items: in_sections(cached, &default_branches),
        selected: 0,
        description_scroll: 0,
        description_max_scroll: std::cell::Cell::new(0),
        title,
        status: with_notice("press r to refresh".into(), notice.as_deref()),
        pending_fetches: 0,
        default_branches,
        last_opened: forge::last_opened(),
        projects,
        role,
        ide: config.ide,
        app,
        forge_default: config.forge,
        help_row: 0,
        fetches: None,
        launching: None,
        unacknowledged: None,
        notice,
        show_help: false,
        started: Instant::now(),
        binary: crate::launch::OwnBinary::at_start(),
    };
    if nothing_cached {
        picker.refresh();
    } else {
        // The cache holds only what the host listed; the local branches
        // are read afresh, behind the list that is already on screen.
        picker.scan_local();
    }
    let mut terminal = ratatui::init();
    let outcome = picker.event_loop(&mut terminal);
    ratatui::restore();
    outcome
}

impl Picker {
    fn event_loop(&mut self, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
        loop {
            self.receive();
            self.receive_launch();
            self.receive_unacknowledged();
            terminal.draw(|frame| self.draw(frame))?;
            if !event::poll(Duration::from_millis(100))? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            // The help menu is also the settings switcher, so while it is open
            // the arrows move and change the settings rather than the list.
            if self.show_help {
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.help_row = self.help_row.saturating_sub(1)
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.help_row = (self.help_row + 1).min(1)
                    }
                    KeyCode::Left => self.cycle_setting(false),
                    KeyCode::Right => self.cycle_setting(true),
                    KeyCode::Char('h' | '?' | 'q') | KeyCode::Esc | KeyCode::Enter => {
                        self.show_help = false
                    }
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(());
                    }
                    _ => {}
                }
                continue;
            }
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.select(self.selected.saturating_sub(1)),
                KeyCode::Down | KeyCode::Char('j') => self.select(self.selected + 1),
                KeyCode::Home => self.select(0),
                KeyCode::End | KeyCode::Char('G') => self.select(usize::MAX),
                KeyCode::PageUp | KeyCode::Char('u') => {
                    self.description_scroll = self.description_scroll.saturating_sub(10)
                }
                KeyCode::PageDown | KeyCode::Char('d') => {
                    self.description_scroll = self
                        .description_scroll
                        .saturating_add(10)
                        .min(self.description_max_scroll.get())
                }
                KeyCode::Enter => self.launch(),
                KeyCode::Char('r') => self.refresh(),
                KeyCode::Char('g') | KeyCode::Char('o') => {
                    if let Some(merge_request) = self.items.get(self.selected) {
                        if merge_request.local {
                            self.status = format!(
                                "{} is a local branch, with no page to open",
                                merge_request.source_branch
                            );
                        } else {
                            let opened = Command::new("open").arg(&merge_request.web_url).output();
                            if let Some(why) = open_failure(&opened) {
                                self.status =
                                    format!("could not open {}: {why}", merge_request.web_url);
                            }
                        }
                    }
                }
                KeyCode::Char('h') | KeyCode::Char('?') => self.show_help = true,
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    /// Opens the selected merge request in the editor on a thread, so the
    /// list stays live, and remembers it as the last one opened.
    fn launch(&mut self) {
        if self.launching.is_some() {
            self.status = "still opening the last one; a fetch may be waiting on git".into();
            return;
        }
        // This process is the old CLI; the editor would call the new one.
        if self
            .binary
            .as_ref()
            .is_some_and(crate::launch::OwnBinary::replaced)
        {
            self.status = STALE_BINARY.into();
            return;
        }
        let Some(merge_request) = self.items.get(self.selected).cloned() else {
            return;
        };
        self.status = format!("opening {} in {}…", label(&merge_request), self.ide.name());
        self.last_opened = Some(forge::remember_opened(&merge_request));
        let (sender, receiver) = mpsc::channel();
        let (unacknowledged, silence) = mpsc::channel();
        let ide = self.ide;
        let app = self.app.clone();
        thread::spawn(
            move || match crate::launch::open(ide, &merge_request, &app) {
                Ok(launched) => {
                    sender.send(Ok(launched.message)).ok();
                    if let Some(problem) = launched.ack.and_then(crate::launch::Ack::wait) {
                        unacknowledged.send(problem).ok();
                    }
                }
                Err(error) => {
                    sender.send(Err(error)).ok();
                }
            },
        );
        self.launching = Some(receiver);
        self.unacknowledged = Some(silence);
    }

    /// Says so when the editor did not pick the last launch up.
    fn receive_unacknowledged(&mut self) {
        let Some(receiver) = &self.unacknowledged else {
            return;
        };
        match receiver.try_recv() {
            Ok(problem) => self.status = problem,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {}
        }
        self.unacknowledged = None;
    }

    /// Steps the focused setting to its next or previous value and applies
    /// it at once: the editor for the next launch, the host with a re-list.
    fn cycle_setting(&mut self, forward: bool) {
        let step = |index: usize, count: usize| {
            if forward {
                (index + 1) % count
            } else {
                (index + count - 1) % count
            }
        };
        if self.help_row == 0 {
            let at = Forge::ALL
                .iter()
                .position(|&forge| forge == self.forge_default)
                .unwrap_or(0);
            self.set_forge(Forge::ALL[step(at, Forge::ALL.len())]);
        } else {
            let at = Ide::ALL
                .iter()
                .position(|&ide| ide == self.ide)
                .unwrap_or(0);
            self.set_ide(Ide::ALL[step(at, Ide::ALL.len())]);
        }
    }

    /// Switches the editor the next launch opens in and remembers it. The
    /// app bundle follows, since the saved one was the old editor's.
    fn set_ide(&mut self, ide: Ide) {
        if ide == self.ide {
            return;
        }
        self.ide = ide;
        self.app = ide.default_app();
        self.persist(|config| {
            config.ide = ide;
            config.app = Some(ide.default_app());
        });
        self.status = format!("editor set to {}", ide.name());
    }

    /// Switches the assumed host and re-reads each clone's remote under it,
    /// then refreshes. A remote that names its own host is unchanged; only a
    /// self-hosted one follows the new assumption.
    fn set_forge(&mut self, forge: Forge) {
        if forge == self.forge_default {
            return;
        }
        self.forge_default = forge;
        self.projects = self
            .projects
            .iter()
            .map(|project| {
                Project::discover(&project.repo, forge).unwrap_or_else(|_| project.clone())
            })
            .collect();
        self.default_branches = self
            .projects
            .iter()
            .map(|project| (project.repo.clone(), project.default_branch.clone()))
            .collect();
        self.persist(|config| config.forge = forge);
        self.status = format!("host set to {}; refreshing…", forge.name());
        self.refresh();
    }

    /// Loads the saved configuration, applies `change`, and writes it back,
    /// so a switch made here outlives the session. A failure to save is left
    /// quiet: the change still holds for this run.
    fn persist(&self, change: impl FnOnce(&mut crate::config::Config)) {
        let mut config = crate::config::Config::load().unwrap_or_default();
        change(&mut config);
        config.save().ok();
    }

    /// Asks GitLab for every project's list on its own thread, unless a
    /// refresh is already running, and brings the clone's remote branches
    /// up to date at the same time, so the diffs Zed draws are against
    /// current bases.
    fn refresh(&mut self) {
        if self.pending_fetches > 0 {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        for project in self.projects.clone() {
            let sender = sender.clone();
            let role = self.role;
            let cached: Vec<MergeRequest> = self
                .items
                .iter()
                .filter(|mr| mr.repo == project.repo && !mr.local)
                .cloned()
                .collect();
            thread::spawn(move || {
                let send = |stage: Result<FetchStage>| sender.send((project.clone(), stage)).ok();
                let listed = forge::fetch_lists(&project, role, &cached);
                // The local branches need only the clone, so they are read
                // whether or not the host answered, against its list where
                // it did and the last one known where it did not.
                scan_local_branches(&project, listed.as_ref().unwrap_or(&cached), &sender);
                let mut list = match listed {
                    Ok(list) => list,
                    Err(error) => {
                        send(Err(error));
                        send(Ok(FetchStage::Done));
                        return;
                    }
                };
                send(Ok(FetchStage::Listed(list.clone())));
                if let Err(error) = forge::fill_details(&project, &mut list) {
                    send(Err(error));
                }
                send(Ok(FetchStage::Detailed(list.clone())));
                // A fetch from a moment ago, as a launch does, is good enough.
                if !forge::git_fetched_recently(&project) {
                    match forge::git(&project.repo, &["fetch", "--prune", "origin"]) {
                        Ok(_) => forge::mark_git_fetched(&project),
                        Err(error) => {
                            send(Err(error));
                        }
                    }
                }
                // GitLab's counts are from the merge base, which shows a
                // squash-merged parent's work again; count the diff Zed will
                // show, but only where the branch has moved since last time.
                for merge_request in &mut list {
                    let tip = forge::git(
                        &project.repo,
                        &[
                            "rev-parse",
                            &format!("origin/{}", merge_request.source_branch),
                        ],
                    )
                    .ok();
                    if tip.is_some() && tip == merge_request.counted_sha {
                        continue;
                    }
                    if let Some((added, removed)) = crate::launch::local_diff_size(merge_request) {
                        merge_request.additions = added;
                        merge_request.deletions = removed;
                        merge_request.counted_sha = tip;
                    }
                }
                forge::write_cache(&project, &list);
                send(Ok(FetchStage::Counted(list.clone())));
                send(Ok(FetchStage::Done));
            });
        }
        self.pending_fetches = self.projects.len();
        self.fetches = Some(receiver);
    }

    /// Reads each project's local branches on a thread of its own, with no
    /// word to the host, for the start, when the list on screen is the
    /// cached one.
    fn scan_local(&mut self) {
        let (sender, receiver) = mpsc::channel();
        for project in &self.projects {
            let listed: Vec<MergeRequest> = self
                .items
                .iter()
                .filter(|mr| mr.repo == project.repo && !mr.local)
                .cloned()
                .collect();
            scan_local_branches(project, &listed, &sender);
        }
        self.fetches = Some(receiver);
    }

    fn receive_launch(&mut self) {
        let Some(receiver) = &self.launching else {
            return;
        };
        let opened = match receiver.try_recv() {
            Ok(Ok(message)) => {
                self.status = message;
                true
            }
            Ok(Err(error)) => {
                self.status = format!("could not open: {error:#}");
                false
            }
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.status = "could not open: launch stopped".into();
                false
            }
        };
        self.launching = None;
        // The launch fetched the clone, so the list's counts and bases can
        // be brought in line with what Zed is now showing.
        if opened {
            self.refresh();
        }
    }

    /// The one host everything on screen is on, or None when the listed
    /// projects are on both.
    fn forge(&self) -> Option<Forge> {
        let mut forges = self
            .projects
            .iter()
            .map(|project| project.forge)
            .chain(self.items.iter().map(|mr| mr.forge));
        let first = forges.next()?;
        forges.all(|forge| forge == first).then_some(first)
    }

    /// `Merge requests`, `Pull requests`, or `Changes` when both hosts are
    /// listed at once.
    fn plural_noun(&self) -> &'static str {
        self.forge().map_or("Changes", Forge::plural_noun)
    }

    fn is_last_opened(&self, merge_request: &MergeRequest) -> bool {
        self.last_opened
            .as_ref()
            .is_some_and(|opened| opened.id == merge_request.id())
    }

    fn select(&mut self, index: usize) {
        let last = self.items.len().saturating_sub(1);
        let index = index.min(last);
        if index != self.selected {
            self.selected = index;
            self.description_scroll = 0;
        }
    }

    fn receive(&mut self) {
        let Some(receiver) = &self.fetches else {
            return;
        };
        loop {
            match receiver.try_recv() {
                Ok((project, Ok(stage))) => {
                    // A stage brings the project's whole list from the
                    // host, or all of its local branches; the other kind
                    // of row is kept as it is.
                    let (fresh, local) = match stage {
                        FetchStage::Listed(list)
                        | FetchStage::Detailed(list)
                        | FetchStage::Counted(list) => (list, false),
                        FetchStage::Local(list) => (list, true),
                        FetchStage::Done => {
                            self.pending_fetches = self.pending_fetches.saturating_sub(1);
                            if self.pending_fetches == 0 && !self.status.starts_with("could not") {
                                let refreshed = format!(
                                    "refreshed {}",
                                    local_time(&chrono::Local::now().to_rfc3339())
                                );
                                self.status = with_notice(refreshed, self.notice.as_deref());
                            }
                            continue;
                        }
                    };
                    let selected = self.items.get(self.selected).map(MergeRequest::id);
                    // A branch the host now lists a change for is that
                    // change, and no longer a local branch.
                    let on_host: HashSet<&str> = fresh
                        .iter()
                        .filter(|mr| !mr.local)
                        .map(|mr| mr.source_branch.as_str())
                        .collect();
                    let mut items: Vec<MergeRequest> = self
                        .items
                        .drain(..)
                        .filter(|mr| {
                            mr.repo != project.repo
                                || (mr.local != local
                                    && !(mr.local && on_host.contains(mr.source_branch.as_str())))
                        })
                        .collect();
                    items.extend(fresh);
                    self.items = in_sections(items, &self.default_branches);
                    self.selected = selected
                        .and_then(|id| self.items.iter().position(|mr| mr.id() == id))
                        .unwrap_or(0);
                }
                Ok((_, Err(error))) => {
                    self.status = format!("could not refresh: {error:#}");
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.pending_fetches = 0;
                    self.fetches = None;
                    return;
                }
            }
        }
    }

    fn draw(&self, frame: &mut Frame) {
        let [list, description] =
            Layout::vertical([Constraint::Percentage(55), Constraint::Min(5)]).areas(frame.area());
        self.draw_list(frame, list);
        self.draw_description(frame, description);
        if self.show_help {
            self.draw_help(frame, description);
        }
    }

    /// The settings switcher and the keys, in a box over the description.
    /// The switcher heads it, since changing the host or editor is the one
    /// thing the menu does beyond listing the keys.
    fn draw_help(&self, frame: &mut Frame, area: Rect) {
        let forge = self.forge().map_or("the web", Forge::name);
        let mut lines: Vec<Line<'static>> = vec![
            Line::from(Span::styled(
                " Settings",
                Style::default().fg(HEADING).bold(),
            )),
            setting_row(
                "Host",
                self.help_row == 0,
                Forge::ALL
                    .iter()
                    .map(|&f| (f.name(), forge_colour(f), f == self.forge_default))
                    .collect(),
            ),
            setting_row(
                "Editor",
                self.help_row == 1,
                Ide::ALL
                    .iter()
                    .map(|&i| (i.name(), ide_colour(i), i == self.ide))
                    .collect(),
            ),
            Line::from(Span::styled(
                "   ↑↓ choose  ←→ change",
                Style::default().fg(DIM),
            )),
            Line::from(""),
            Line::from(Span::styled(" Keys", Style::default().fg(HEADING).bold())),
        ];
        let keys = [
            ("↑↓  j k", "move".to_string()),
            ("⏎", format!("open in {}", self.ide.name())),
            ("g  o", format!("open on {forge}")),
            ("r", "refresh".to_string()),
            ("u  d", "scroll the description".to_string()),
            ("Home  End  G", "first, last".to_string()),
            ("h  ?  esc", "close this help".to_string()),
            ("q", "quit".to_string()),
        ];
        lines.extend(keys.iter().map(|(key, action)| {
            Line::from(vec![
                Span::styled(format!(" {key:<13}"), Style::default().fg(NUMBER)),
                Span::raw(action.clone()),
            ])
        }));

        let width = 48.min(area.width.saturating_sub(2));
        let height = u16::try_from(lines.len() + 2)
            .unwrap_or(u16::MAX)
            .min(area.height);
        let popup = Rect {
            x: area.x + (area.width.saturating_sub(width)) / 2,
            y: area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title(" Settings & keys ");
        frame.render_widget(Clear, popup);
        frame.render_widget(Paragraph::new(lines).block(block), popup);
    }

    /// The spinner frame for this draw, while a refresh runs.
    fn spinner(&self) -> Option<&'static str> {
        (self.pending_fetches > 0).then(|| {
            let tick = self.started.elapsed().as_millis() / 100;
            SPINNER[usize::try_from(tick % 10).unwrap_or(0)]
        })
    }

    fn draw_list(&self, frame: &mut Frame, area: Rect) {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(DIM))
            .title(Line::from(vec![
                Span::raw(format!(" {} to review · ", self.plural_noun())),
                Span::styled(self.title.clone(), Style::default().bold()),
                Span::raw(" "),
            ]));

        // The parent of a stacked merge request, for the branch column.
        let parent_by_source: HashMap<(&PathBuf, &str), u64> = self
            .items
            .iter()
            .filter(|mr| !mr.local)
            .map(|mr| ((&mr.repo, mr.source_branch.as_str()), mr.iid))
            .collect();

        let base = |mr: &MergeRequest| {
            base_cell(
                mr,
                parent_by_source
                    .get(&(&mr.repo, mr.target_branch.as_str()))
                    .copied(),
            )
        };
        let widest = |heading: &str, cell: &dyn Fn(&MergeRequest) -> usize| {
            let widest = self.items.iter().map(cell).max().unwrap_or(0);
            u16::try_from(widest.max(heading.len())).unwrap_or(u16::MAX)
        };
        let wants = Wants {
            title: widest("Title", &|mr| title_cell(mr).width()),
            author: widest("Author", &|mr| author_cell(mr).width()).min(20),
            base: widest("Base", &|mr| base(mr).width()).min(16),
            diff: widest("Diff", &|mr| diff_cell(mr).width()),
            comments: [false, true].map(|short| {
                widest(comments_heading(short), &|mr| {
                    comment_summary(mr, short).width()
                })
            }),
            approved: [false, true].map(|short| {
                widest(approved_heading(short), &|mr| {
                    Line::raw(approval_summary(mr, short)).width()
                })
            }),
            updated: [false, true]
                .map(|short| widest("Updated", &|mr| updated_text(mr, short).len())),
        };
        // The border takes one column on each side.
        let columns = Columns::fit(area.width.saturating_sub(2), &wants);

        let change_rows = self.items.iter().enumerate().map(|(index, mr)| {
            let selected = index == self.selected;
            let opened = self.is_last_opened(mr);
            let guide = if mr.depth > 0 {
                format!("{}└", "  ".repeat(mr.depth - 1))
            } else {
                String::new()
            };
            let number = Line::from(vec![
                Span::styled(
                    if selected { "▶ " } else { "  " },
                    Style::default().fg(NUMBER),
                ),
                Span::styled(guide, Style::default().fg(DIM)),
                Span::styled(
                    mr.number(),
                    Style::default().fg(if opened {
                        OPENED
                    } else if mr.local {
                        LOCAL
                    } else {
                        NUMBER
                    }),
                ),
                Span::styled(
                    if opened {
                        format!(" {OPENED_MARK}")
                    } else {
                        String::new()
                    },
                    Style::default().fg(OPENED),
                ),
            ]);
            let updated = Span::styled(
                updated_text(mr, columns.short_updated),
                Style::default().fg(DIM),
            );
            let approved = Span::styled(
                approval_summary(mr, columns.short_approved),
                Style::default().fg(APPROVED),
            );
            let mut cells = vec![
                Cell::from(number),
                Cell::from(title_cell(mr)),
                Cell::from(author_cell(mr)),
            ];
            if columns.base.is_some() {
                cells.push(Cell::from(base(mr)));
            }
            cells.extend([
                Cell::from(diff_cell(mr)),
                Cell::from(comment_summary(mr, columns.short_comments)),
                Cell::from(approved),
                Cell::from(updated),
            ]);
            let row = Row::new(cells);
            if selected {
                row.style(Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED))
            } else {
                row
            }
        });

        // With local branches in the list, they and the host's changes
        // each get a heading. A heading is a row of the table that cannot
        // be selected, so the selected row sits further down than its item.
        let sectioned = self.items.iter().any(|mr| mr.local);
        let mut rows = Vec::new();
        let mut selected_row = 0;
        let mut section = None;
        for ((index, mr), row) in self.items.iter().enumerate().zip(change_rows) {
            if sectioned && section != Some(mr.local) {
                if section.is_some() {
                    // A blank line between the sections; `Row::default`
                    // has no height.
                    rows.push(Row::new([""]));
                }
                let heading = if mr.local {
                    LOCAL_HEADING
                } else {
                    self.plural_noun()
                };
                rows.push(Row::new([heading]).style(Style::default().fg(HEADING).bold()));
                section = Some(mr.local);
            }
            if index == self.selected {
                selected_row = rows.len();
            }
            rows.push(row);
        }

        // The title takes what the other columns leave.
        let mut widths = vec![
            Constraint::Length(NUMBER_WIDTH),
            Constraint::Fill(1),
            Constraint::Length(columns.author),
        ];
        let mut headings = vec!["", "Title", "Author"];
        if let Some(base) = columns.base {
            widths.push(Constraint::Length(base));
            headings.push("Base");
        }
        widths.extend(
            [
                columns.diff,
                columns.comments,
                columns.approved,
                columns.updated,
            ]
            .map(Constraint::Length),
        );
        headings.extend([
            "Diff",
            comments_heading(columns.short_comments),
            approved_heading(columns.short_approved),
            "Updated",
        ]);
        let header =
            Row::new(headings).style(Style::default().fg(DIM).add_modifier(Modifier::BOLD));
        let table = Table::new(rows, widths)
            .header(header)
            .column_spacing(COLUMN_SPACING)
            .block(block);
        let mut state = TableState::default().with_selected(Some(selected_row));
        frame.render_stateful_widget(table, area, &mut state);
    }

    /// The number of the listed change that this one is stacked on.
    fn parent(&self, merge_request: &MergeRequest) -> Option<u64> {
        self.items
            .iter()
            .filter(|_| merge_request.stacked)
            .find(|other| {
                !other.local
                    && other.repo == merge_request.repo
                    && other.source_branch == merge_request.target_branch
            })
            .map(|other| other.iid)
    }

    fn draw_description(&self, frame: &mut Frame, area: Rect) {
        // Narrow windows cut the footer from the right, so the status comes
        // last but the hints give way to a single `h help` first.
        let mut footer = vec![key_hint("h", "help")];
        if let Some(opened) = &self.last_opened
            && let Some(merge_request) = self.items.iter().find(|mr| mr.id() == opened.id)
        {
            footer.push(Span::styled(
                format!(
                    " {OPENED_MARK} {} opened {} ",
                    label(merge_request),
                    local_time(&opened.at)
                ),
                Style::default().fg(OPENED),
            ));
        }
        // The spinner stands in for a stale "refreshed" time; an error or an
        // opened message is still worth reading beside it.
        let stale = self.status.starts_with("refreshed") || self.status.starts_with("press r");
        let status = match self.spinner() {
            Some(spinner) if stale => format!(" {spinner} "),
            Some(spinner) => format!(" {spinner} {} ", self.status),
            None => format!(" {} ", self.status),
        };
        footer.push(Span::styled(status, Style::default().fg(DIM).italic()));
        let footer = Line::from(footer);
        let Some(merge_request) = self.items.get(self.selected) else {
            let loading = format!(" No open {}.", self.plural_noun().to_lowercase());
            let text: &str = if self.pending_fetches == 0 {
                &loading
            } else {
                " Loading…"
            };
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(DIM))
                .title_bottom(footer);
            frame.render_widget(Paragraph::new(text).block(block), area);
            return;
        };

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(DIM))
            .title(Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    merge_request.number(),
                    Style::default().fg(if merge_request.local { LOCAL } else { NUMBER }),
                ),
                Span::raw(" · "),
                Span::styled(merge_request.title.clone(), Style::default().bold()),
                Span::raw(" "),
            ]))
            .title_bottom(footer);
        let text = merge_request
            .description
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or("(no description)");
        // A local branch has no page; its description starts with where
        // its worktree is instead.
        let mut lines = Vec::new();
        if !merge_request.local {
            lines.push(Line::from(Span::styled(
                format!(" {}", merge_request.web_url),
                Style::default().fg(DIM),
            )));
            let mut branch = vec![
                Span::raw(" "),
                Span::styled(
                    merge_request.source_branch.clone(),
                    Style::default().fg(CODE),
                ),
                Span::styled(
                    format!(" → {}", merge_request.target_branch),
                    Style::default().fg(DIM),
                ),
            ];
            if let Some(parent) = self.parent(merge_request) {
                branch.push(Span::styled(
                    format!(" ({})", merge_request.forge.number(parent)),
                    Style::default().fg(STACKED),
                ));
            }
            lines.push(Line::from(branch));
        }
        if !merge_request.approved_by.is_empty() {
            lines.push(Line::from(Span::styled(
                format!(" ✓ Approved by {}", merge_request.approved_by.join(", ")),
                Style::default().fg(APPROVED),
            )));
        }
        if !lines.is_empty() {
            lines.push(Line::from(""));
        }
        lines.extend(render_markdown(text));
        let inner = block.inner(area);
        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
        let max_scroll = paragraph
            .line_count(inner.width)
            .saturating_sub(usize::from(inner.height));
        let max_scroll = u16::try_from(max_scroll).unwrap_or(u16::MAX);
        self.description_max_scroll.set(max_scroll);
        frame.render_widget(
            paragraph
                .scroll((self.description_scroll.min(max_scroll), 0))
                .block(block),
            area,
        );
    }
}

/// Orders the list as two sections: the host's changes as stacks, then
/// the user's local branches, newest first. A local branch built on a
/// change stays in its own section and names that change as its base.
fn in_sections(
    items: Vec<MergeRequest>,
    default_branches: &HashMap<PathBuf, String>,
) -> Vec<MergeRequest> {
    let (local, hosted): (Vec<_>, Vec<_>) = items.into_iter().partition(|mr| mr.local);
    let mut ordered = forge::order_as_stacks(hosted, default_branches);
    ordered.extend(forge::order_as_stacks(local, default_branches));
    ordered
}

/// What to call a change in a sentence: its number, or the name of a local
/// branch, which has none.
/// `status`, followed by `notice` when there is one.
fn with_notice(status: String, notice: Option<&str>) -> String {
    match notice {
        Some(notice) => format!("{status} · {notice}"),
        None => status,
    }
}

/// Why `open` could not open a page, or None when it did.
fn open_failure(opened: &std::io::Result<std::process::Output>) -> Option<String> {
    match opened {
        Err(error) => Some(format!("running open: {error}")),
        Ok(output) if !output.status.success() => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Some(
                stderr
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map_or_else(
                        || format!("open exited with {}", output.status),
                        str::to_string,
                    ),
            )
        }
        Ok(_) => None,
    }
}

fn label(merge_request: &MergeRequest) -> String {
    if merge_request.local {
        merge_request.source_branch.clone()
    } else {
        merge_request.number()
    }
}

/// Reads the project's local branches on a thread of its own and sends
/// them as a [`FetchStage::Local`]. `listed` is what the host lists for the
/// project; a branch with a change there is left to that change.
fn scan_local_branches(
    project: &Project,
    listed: &[MergeRequest],
    sender: &mpsc::Sender<FetchResult>,
) {
    let on_host: HashSet<String> = listed.iter().map(|mr| mr.source_branch.clone()).collect();
    let project = project.clone();
    let sender = sender.clone();
    thread::spawn(move || {
        let local = crate::local::branches(&project, &on_host);
        sender.send((project, Ok(FetchStage::Local(local)))).ok();
    });
}

/// The widest cell of each column, its heading included. A column with a
/// short form gives two widths: the full form, then the short one.
struct Wants {
    title: u16,
    author: u16,
    base: u16,
    diff: u16,
    comments: [u16; 2],
    approved: [u16; 2],
    updated: [u16; 2],
}

/// How wide each column of the list is, and which are in their short form.
/// The title is not here: it takes what these leave.
#[derive(Debug, PartialEq)]
struct Columns {
    author: u16,
    /// None when the column is left out.
    base: Option<u16>,
    diff: u16,
    comments: u16,
    approved: u16,
    updated: u16,
    short_comments: bool,
    short_approved: bool,
    short_updated: bool,
}

impl Columns {
    /// Gives each column the width of what it holds. Where that leaves the
    /// title too little of `width`, the others give way in this order: the
    /// author is cut, the comments and then the approvals take their short
    /// form, the base goes, and the update loses its time of day.
    fn fit(width: u16, wants: &Wants) -> Self {
        let mut columns = Self {
            author: wants.author,
            base: Some(wants.base),
            diff: wants.diff,
            comments: wants.comments[0],
            approved: wants.approved[0],
            updated: wants.updated[0],
            short_comments: false,
            short_approved: false,
            short_updated: false,
        };
        // No title needs more than the longest one.
        let comfort = wants.title.min(TITLE_COMFORT);
        let floor = wants.title.min(TITLE_FLOOR);

        let short = comfort.saturating_sub(columns.title(width));
        columns.author -= short.min(columns.author.saturating_sub(AUTHOR_MIN));
        if columns.title(width) < comfort {
            columns.short_comments = true;
            columns.comments = wants.comments[1];
        }
        if columns.title(width) < comfort {
            columns.short_approved = true;
            columns.approved = wants.approved[1];
        }
        if columns.title(width) < floor {
            columns.base = None;
        }
        if columns.title(width) < floor {
            columns.short_updated = true;
            columns.updated = wants.updated[1];
        }
        columns
    }

    /// What the title gets of `width`: all but the other columns and the
    /// space after each.
    fn title(&self, width: u16) -> u16 {
        let others = [
            Some(NUMBER_WIDTH),
            Some(self.author),
            self.base,
            Some(self.diff),
            Some(self.comments),
            Some(self.approved),
            Some(self.updated),
        ];
        let taken: u16 = others
            .iter()
            .flatten()
            .map(|column| column + COLUMN_SPACING)
            .sum();
        width.saturating_sub(taken)
    }
}

/// The title, with `Draft ·` before it where the title does not say so.
fn title_cell(merge_request: &MergeRequest) -> Line<'static> {
    let mut title = styled_title(&merge_request.title);
    if merge_request.draft
        && !merge_request
            .title
            .to_ascii_lowercase()
            .starts_with("draft")
    {
        title.spans.insert(
            0,
            Span::styled("Draft · ", Style::default().fg(DRAFT).italic()),
        );
    }
    title
}

fn author_cell(merge_request: &MergeRequest) -> Span<'static> {
    if merge_request.mine {
        Span::styled("you", Style::default().fg(NUMBER))
    } else {
        Span::styled(
            merge_request.author_name().to_string(),
            Style::default().fg(AUTHOR),
        )
    }
}

/// `→ main`, or `↑ !1628` for a change stacked on the listed change
/// `parent`.
fn base_cell(merge_request: &MergeRequest, parent: Option<u64>) -> Span<'static> {
    if !merge_request.stacked {
        return Span::styled(
            format!("→ {}", merge_request.target_branch),
            Style::default().fg(DIM),
        );
    }
    let base = match parent {
        Some(parent) => merge_request.forge.number(parent),
        None => merge_request.target_branch.clone(),
    };
    Span::styled(format!("↑ {base}"), Style::default().fg(STACKED))
}

fn diff_cell(merge_request: &MergeRequest) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!("+{}", merge_request.additions),
            Style::default().fg(ADDED),
        ),
        Span::raw(" "),
        Span::styled(
            format!("−{}", merge_request.deletions),
            Style::default().fg(REMOVED),
        ),
    ])
}

/// When the host last updated the change; `short` gives the date alone.
fn updated_text(merge_request: &MergeRequest, short: bool) -> String {
    if short {
        local_date(&merge_request.updated_at)
    } else {
        local_time(&merge_request.updated_at)
    }
}

fn comments_heading(short: bool) -> &'static str {
    if short { "Cmts" } else { "Comments" }
}

fn approved_heading(short: bool) -> &'static str {
    if short { "Appr" } else { "Approved" }
}

/// `12`, with `· 3 you` when some of the comments are the user's own;
/// nothing when there are none. The short form is `12 · 3`.
fn comment_summary(merge_request: &MergeRequest, short: bool) -> Line<'static> {
    if merge_request.comment_count == 0 {
        return Line::from("");
    }
    let mut spans = vec![Span::styled(
        merge_request.comment_count.to_string(),
        Style::default().fg(DIM),
    )];
    if merge_request.my_comment_count > 0 {
        let mine = merge_request.my_comment_count;
        spans.push(Span::styled(
            if short {
                format!(" · {mine}")
            } else {
                format!(" · {mine} you")
            },
            Style::default().fg(NUMBER),
        ));
    }
    Line::from(spans)
}

/// `✓ you`, `✓ you +2`, or `✓ 3`, for the approved column; nothing when no
/// one has approved. The short form leaves out the `+2`.
fn approval_summary(merge_request: &MergeRequest, short: bool) -> String {
    let count = merge_request.approved_by.len();
    if count == 0 {
        String::new()
    } else if merge_request.user_has_approved {
        match count - 1 {
            others if others > 0 && !short => format!("✓ you +{others}"),
            _ => "✓ you".to_string(),
        }
    } else {
        format!("✓ {count}")
    }
}

fn key_hint(key: &str, action: &str) -> Span<'static> {
    Span::styled(format!(" {key} {action} "), Style::default().fg(DIM))
}

/// One switcher row in the help menu: a label, then each option, the chosen
/// one marked and in its brand colour and the rest dimmed. `▶` points at the
/// row the arrows are changing.
fn setting_row(label: &str, focused: bool, options: Vec<(&str, Color, bool)>) -> Line<'static> {
    let mut spans = vec![
        Span::styled(
            if focused { " ▶ " } else { "   " },
            Style::default().fg(NUMBER),
        ),
        Span::styled(format!("{label:<7}"), Style::default().fg(DIM)),
    ];
    for (name, colour, chosen) in options {
        if chosen {
            spans.push(Span::styled(
                format!("● {name}"),
                Style::default().fg(colour).bold(),
            ));
        } else {
            spans.push(Span::styled(format!("  {name}"), Style::default().fg(DIM)));
        }
        spans.push(Span::raw("  "));
    }
    Line::from(spans)
}

/// Each host's own colour: GitLab's orange, GitHub's near-white.
fn forge_colour(forge: Forge) -> Color {
    match forge {
        Forge::Gitlab => Color::Rgb(252, 109, 38),
        Forge::Github => Color::Rgb(219, 222, 229),
    }
}

/// Each editor's own colour, kept apart so two blues do not read alike.
fn ide_colour(ide: Ide) -> Color {
    match ide {
        Ide::Zed => Color::Rgb(8, 116, 209),
        Ide::VsCode => Color::Rgb(0, 160, 235),
        Ide::Cursor => Color::Rgb(160, 160, 160),
    }
}

/// An RFC 3339 timestamp as `19 Oct 11:32` in local time, or the date alone
/// when the time cannot be read.
fn local_time(timestamp: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(timestamp) {
        Ok(time) => time
            .with_timezone(&chrono::Local)
            .format("%-d %b %H:%M")
            .to_string(),
        Err(_) => short_date(timestamp.get(..10).unwrap_or(timestamp)),
    }
}

/// An RFC 3339 timestamp as `19 Oct`, the date in local time.
fn local_date(timestamp: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(timestamp) {
        Ok(time) => time
            .with_timezone(&chrono::Local)
            .format("%-d %b")
            .to_string(),
        Err(_) => short_date(timestamp.get(..10).unwrap_or(timestamp)),
    }
}

/// `2026-10-19` as `19 Oct`.
fn short_date(day: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut parts = day.splitn(3, '-');
    let (Some(_year), Some(month), Some(date)) = (parts.next(), parts.next(), parts.next()) else {
        return day.to_string();
    };
    let month = month
        .parse::<usize>()
        .ok()
        .and_then(|month| MONTHS.get(month.wrapping_sub(1)))
        .copied()
        .unwrap_or(month);
    format!("{} {month}", date.trim_start_matches('0'))
}

/// The conventional-commit prefix dimmed, so the subject stands out.
fn styled_title(title: &str) -> Line<'static> {
    match title.split_once(": ") {
        Some((kind, subject)) if kind.len() <= 24 && !kind.contains(' ') => Line::from(vec![
            Span::styled(format!("{kind}: "), Style::default().fg(DIM)),
            Span::raw(subject.to_string()),
        ]),
        _ => Line::from(title.to_string()),
    }
}

/// A light reading of markdown for the terminal: headings, bullets, bold,
/// inline code, and links shown as their text. Runs of blank lines collapse.
fn render_markdown(text: &str) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut previous_blank = true;
    let mut in_code_block = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.trim_start().starts_with("```") {
            in_code_block = !in_code_block;
            previous_blank = false;
            continue;
        }
        if in_code_block {
            lines.push(Line::from(Span::styled(
                format!("   {line}"),
                Style::default().fg(CODE),
            )));
            previous_blank = false;
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            if !previous_blank {
                lines.push(Line::from(""));
            }
            previous_blank = true;
            continue;
        }
        previous_blank = false;
        if trimmed.starts_with("<details") || trimmed.starts_with("</details") {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let heading = rest.trim_start_matches('#').trim();
            lines.push(Line::from(Span::styled(
                format!(" {heading}"),
                Style::default().fg(HEADING).bold(),
            )));
            continue;
        }
        if let Some(summary) = trimmed
            .strip_prefix("<summary>")
            .and_then(|rest| rest.strip_suffix("</summary>"))
        {
            lines.push(Line::from(Span::styled(
                format!(" {summary}"),
                Style::default().fg(HEADING).bold(),
            )));
            continue;
        }
        let indent = line.len() - trimmed.len();
        let (prefix, body) = if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            (format!("{}  • ", " ".repeat(indent)), rest)
        } else {
            (format!("{} ", " ".repeat(indent)), trimmed)
        };
        let mut spans = vec![Span::raw(prefix)];
        spans.extend(inline_spans(body));
        lines.push(Line::from(spans));
    }
    lines
}

/// Inline markdown: `code`, **bold**, and [text](url).
fn inline_spans(text: &str) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let next_code = rest.find('`');
        let next_bold = rest.find("**");
        let next_link = rest.find('[');
        let next = [next_code, next_bold, next_link]
            .into_iter()
            .flatten()
            .min();
        let Some(start) = next else {
            spans.push(Span::raw(rest.to_string()));
            break;
        };
        if start > 0 {
            spans.push(Span::raw(rest[..start].to_string()));
        }
        let tail = &rest[start..];
        if let Some(inner) = tail.strip_prefix('`') {
            if let Some(end) = inner.find('`') {
                spans.push(Span::styled(
                    inner[..end].to_string(),
                    Style::default().fg(CODE),
                ));
                rest = &inner[end + 1..];
                continue;
            }
        } else if let Some(inner) = tail.strip_prefix("**") {
            if let Some(end) = inner.find("**") {
                spans.push(Span::styled(
                    inner[..end].to_string(),
                    Style::default().bold(),
                ));
                rest = &inner[end + 2..];
                continue;
            }
        } else if let Some(inner) = tail.strip_prefix('[')
            && let Some((label, after)) = inner.split_once("](")
            && let Some(end) = after.find(')')
        {
            spans.push(Span::styled(
                label.to_string(),
                Style::default().underlined(),
            ));
            rest = &after[end + 1..];
            continue;
        }
        // Not markup after all: emit the character and move on.
        let char_len = tail.chars().next().map_or(1, char::len_utf8);
        spans.push(Span::raw(tail[..char_len].to_string()));
        rest = &tail[char_len..];
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_shorten_and_titles_dim_their_kind() {
        assert_eq!(short_date("2026-10-19"), "19 Oct");
        assert_eq!(short_date("2026-01-05"), "5 Jan");
        assert_eq!(short_date("odd"), "odd");
        assert!(local_time("2026-10-19T10:00:00.000Z").starts_with("19 Oct "));
        assert_eq!(
            local_time("2026-10-19T10:00:00.000Z").len(),
            "19 Oct 11:00".len()
        );
        assert_eq!(local_time("2026-10-19"), "19 Oct");
        let line = styled_title("feat(kernel): a reply is a result");
        assert_eq!(line.spans.len(), 2);
        assert_eq!(line.spans[1].content, "a reply is a result");
        assert_eq!(styled_title("Plain title").spans.len(), 1);
    }

    #[test]
    fn frame_lays_out_columns_and_description() {
        use ratatui::{Terminal, backend::TestBackend};
        let mr = |iid: u64, title: &str, source: &str, target: &str, depth: usize| MergeRequest {
            iid,
            title: title.into(),
            description: Some(
                "## Why\n\nA `reply` becomes a **stored** result.\n- one\n- two".into(),
            ),
            author: Some(crate::forge::Author {
                name: "Tim Barnes".into(),
                username: "tim".into(),
            }),
            source_branch: source.into(),
            target_branch: target.into(),
            updated_at: "2026-10-19T10:00:00Z".into(),
            web_url: "https://gitlab.com/x/-/merge_requests/1628".into(),
            repo: PathBuf::from("/r"),
            forge: Forge::Gitlab,
            depth,
            stacked: target != "main",
            approved_by: if depth == 0 {
                vec!["Tim Barnes".into(), "Jack Walters".into()]
            } else {
                Vec::new()
            },
            user_has_approved: depth == 0,
            additions: 193,
            deletions: 6,
            comment_count: 11,
            my_comment_count: if depth == 0 { 3 } else { 0 },
            diff_refs: None,
            draft: depth == 1,
            mine: depth == 1,
            local: false,
            review_base_sha: None,
            counted_sha: None,
            details_current: false,
        };
        let mut picker = Picker {
            items: vec![
                mr(
                    1628,
                    "feat(kernel): a decision-scoped tool reply is a tool result",
                    "a",
                    "main",
                    0,
                ),
                mr(
                    1629,
                    "feat(kernel): a cited tool result is read as a number",
                    "b",
                    "a",
                    1,
                ),
            ],
            selected: 0,
            description_scroll: 0,
            description_max_scroll: std::cell::Cell::new(0),
            title: "group/project".into(),
            status: "up to date".into(),
            pending_fetches: 0,
            default_branches: HashMap::new(),
            projects: Vec::new(),
            role: Role::Reviewer,
            ide: Ide::Zed,
            app: PathBuf::from("/Applications/Zed.app"),
            forge_default: Forge::Gitlab,
            help_row: 0,
            fetches: None,
            last_opened: Some(LastOpened {
                id: "https://gitlab.com/x/-/merge_requests/1628".into(),
                at: "2026-10-19T11:32:00+01:00".into(),
            }),
            launching: None,
            unacknowledged: None,
            notice: None,
            show_help: false,
            started: Instant::now(),
            binary: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(130, 22)).unwrap();
        terminal.draw(|frame| picker.draw(frame)).unwrap();
        let frame: Vec<String> = (0..22)
            .map(|y| {
                (0..130)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        for line in &frame {
            eprintln!("{line}");
        }
        let text = frame.join("\n");
        assert!(text.contains("▶ !1628 ●"));
        assert!(text.contains("└!1629"));
        assert!(text.contains("● !1628 opened 19 Oct"));
        assert!(text.contains("✓ you +1"));
        assert!(text.contains("+193 −6"));
        assert!(text.contains("11 · 3 you"));
        // The title has what the other columns leave: all but its end.
        assert!(text.contains("Draft · feat(kernel): a cited tool result is r  you"));
        assert!(text.contains("│ a → main"));
        assert!(text.contains("✓ Approved by Tim Barnes, Jack Walters"));
        assert!(text.contains("↑ !1628"));
        assert!(text.contains("19 Oct 1"));
        assert!(text.contains(" Why"));
        assert!(text.contains("• one"));

        // A narrow window keeps the title: the other columns take their
        // short forms and the base goes. The description still names the
        // branch, and the change that it is stacked on.
        picker.selected = 1;
        let mut terminal = Terminal::new(TestBackend::new(92, 20)).unwrap();
        terminal.draw(|frame| picker.draw(frame)).unwrap();
        let text: String = (0..20)
            .map(|y| {
                (0..92)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        eprintln!("{text}");
        assert!(text.contains("Title"), "{text}");
        assert!(
            text.contains("Author    Diff     Cmts    Appr   Updated"),
            "{text}"
        );
        assert!(
            text.contains("feat(kernel): a decision-scoped  Tim Barn"),
            "{text}"
        );
        assert!(text.contains("11 · 3  ✓ you  19 Oct"), "{text}");
        assert!(!text.contains("Base"), "{text}");
        assert!(!text.contains("↑ !1628"), "{text}");
        assert!(text.contains("│ b → a (!1628)"), "{text}");
    }

    /// The columns give way for the title in order: the author, the
    /// comments, the approvals, the base, and the time of day.
    #[test]
    fn columns_give_way_to_the_title_in_order() {
        let wants = Wants {
            title: 60,
            author: 15,
            base: 7,
            diff: 10,
            comments: [10, 6],
            approved: [8, 5],
            updated: [12, 7],
        };
        let full = Columns {
            author: 15,
            base: Some(7),
            diff: 10,
            comments: 10,
            approved: 8,
            updated: 12,
            short_comments: false,
            short_approved: false,
            short_updated: false,
        };
        // 90 is what the full columns and their spacing take.
        assert_eq!(Columns::fit(90 + 40, &wants), full);
        // The author gives only what the title is short of.
        let cut = Columns::fit(90 + 36, &wants);
        assert_eq!(cut, Columns { author: 11, ..full });
        assert_eq!(cut.title(90 + 36), 40);
        let short_comments = Columns {
            author: 8,
            comments: 6,
            short_comments: true,
            ..full
        };
        assert_eq!(Columns::fit(90 + 32, &wants), short_comments);
        let short_approved = Columns {
            approved: 5,
            short_approved: true,
            ..short_comments
        };
        assert_eq!(Columns::fit(90 + 28, &wants), short_approved);
        // The title has 30 here, so the base stays.
        assert_eq!(Columns::fit(90 + 16, &wants), short_approved);
        let no_base = Columns {
            base: None,
            ..short_approved
        };
        assert_eq!(Columns::fit(90 + 15, &wants), no_base);
        let date_only = Columns {
            updated: 7,
            short_updated: true,
            ..no_base
        };
        assert_eq!(Columns::fit(90, &wants), date_only);
        assert_eq!(date_only.title(90), 28);

        // Short titles ask for no more than their length.
        let short_titles = Wants { title: 12, ..wants };
        assert_eq!(Columns::fit(90 + 12, &short_titles), full);
    }

    /// The same screen for a GitHub repository calls things what GitHub
    /// calls them: `#1628`, not `!1628`, and pull requests, not merge
    /// requests.
    #[test]
    fn a_github_list_is_headed_and_numbered_githubs_way() {
        use ratatui::{Terminal, backend::TestBackend};
        let picker = Picker {
            items: vec![MergeRequest {
                iid: 1628,
                title: "Read a reply as a result".into(),
                description: Some("Because.".into()),
                author: Some(crate::forge::Author {
                    name: "ada".into(),
                    username: "ada".into(),
                }),
                source_branch: "ada/reply".into(),
                target_branch: "main".into(),
                updated_at: "2026-10-19T10:00:00Z".into(),
                web_url: "https://github.com/owner/repo/pull/1628".into(),
                repo: PathBuf::from("/r"),
                forge: Forge::Github,
                depth: 0,
                stacked: false,
                approved_by: vec!["bob".into()],
                user_has_approved: false,
                additions: 12,
                deletions: 3,
                comment_count: 2,
                my_comment_count: 1,
                diff_refs: None,
                draft: false,
                mine: false,
                local: false,
                review_base_sha: None,
                counted_sha: None,
                details_current: false,
            }],
            selected: 0,
            description_scroll: 0,
            description_max_scroll: std::cell::Cell::new(0),
            title: "owner/repo".into(),
            status: "up to date".into(),
            pending_fetches: 0,
            default_branches: HashMap::new(),
            projects: Vec::new(),
            role: Role::Reviewer,
            ide: Ide::Zed,
            app: PathBuf::from("/Applications/Zed.app"),
            forge_default: Forge::Github,
            help_row: 0,
            fetches: None,
            last_opened: None,
            launching: None,
            unacknowledged: None,
            notice: None,
            show_help: true,
            started: Instant::now(),
            binary: None,
        };
        // Tall enough that the open settings-and-keys panel is not truncated.
        let mut terminal = Terminal::new(TestBackend::new(130, 28)).unwrap();
        terminal.draw(|frame| picker.draw(frame)).unwrap();
        let text: String = (0..28)
            .map(|y| {
                (0..130)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Pull requests to review"), "{text}");
        assert!(text.contains("▶ #1628"), "{text}");
        assert!(text.contains("open on GitHub"), "{text}");
        assert!(text.contains("scroll the description"), "{text}");
        assert!(!text.contains("!1628"), "{text}");
        // The help menu is now also the host and editor switcher.
        assert!(text.contains("Settings"), "{text}");
        assert!(text.contains("Host"), "{text}");
        assert!(text.contains("Editor"), "{text}");
        assert!(text.contains("GitLab") && text.contains("GitHub"), "{text}");
        assert!(text.contains("Cursor"), "{text}");
    }

    fn picker_of(items: Vec<MergeRequest>) -> Picker {
        Picker {
            items,
            selected: 0,
            description_scroll: 0,
            description_max_scroll: std::cell::Cell::new(0),
            title: "group/project".into(),
            status: "up to date".into(),
            pending_fetches: 0,
            default_branches: HashMap::new(),
            projects: Vec::new(),
            role: Role::Reviewer,
            ide: Ide::Zed,
            app: PathBuf::from("/Applications/Zed.app"),
            forge_default: Forge::Gitlab,
            help_row: 0,
            fetches: None,
            last_opened: None,
            launching: None,
            unacknowledged: None,
            notice: None,
            show_help: false,
            started: Instant::now(),
            binary: None,
        }
    }

    fn hosted(iid: u64, source: &str) -> MergeRequest {
        MergeRequest {
            iid,
            title: format!("change {iid}"),
            source_branch: source.into(),
            target_branch: "main".into(),
            updated_at: "2026-10-19T10:00:00Z".into(),
            web_url: format!("https://gitlab.com/x/-/merge_requests/{iid}"),
            repo: PathBuf::from("/r"),
            ..Default::default()
        }
    }

    fn local(branch: &str) -> MergeRequest {
        MergeRequest {
            title: branch.into(),
            description: Some(format!(
                "`/work/{branch}`\n\n2 commits not in `main`\n\n- feat: one\n- fix: two\n"
            )),
            source_branch: branch.into(),
            target_branch: "main".into(),
            updated_at: "2026-10-20T10:00:00Z".into(),
            repo: PathBuf::from("/r"),
            additions: 40,
            deletions: 2,
            mine: true,
            local: true,
            ..Default::default()
        }
    }

    /// Enter opens nothing once an update has replaced the CLI under the
    /// list, and says to start it again.
    #[test]
    fn a_list_older_than_the_installed_cli_opens_nothing() {
        let dir =
            std::env::temp_dir().join(format!("changewalk-stale-list-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("changewalk");
        std::fs::write(&file, "old").unwrap();
        let mut picker = picker_of(vec![local("my-work")]);
        picker.binary = crate::launch::OwnBinary::at(file.clone());
        std::fs::write(&file, "newer").unwrap();

        picker.launch();
        assert_eq!(picker.status, STALE_BINARY);
        assert!(picker.launching.is_none());
        assert!(picker.last_opened.is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A local branch is listed by its name under `local`, as the user's
    /// own, and its description starts with where it is, not with a page.
    #[test]
    fn a_local_branch_is_drawn_by_name_with_no_number_or_page() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut built_on = local("built-on-7");
        built_on.target_branch = "theirs".into();
        built_on.updated_at = "2026-10-18T10:00:00Z".into();
        let defaults = HashMap::from([(PathBuf::from("/r"), "main".to_string())]);
        // The branches are given first, and still come second.
        let mut picker = picker_of(in_sections(
            vec![built_on, local("my-work"), hosted(7, "theirs")],
            &defaults,
        ));
        picker.selected = 1;
        picker.last_opened = Some(LastOpened {
            id: local("my-work").id(),
            at: "2026-10-19T11:32:00+01:00".into(),
        });
        let mut terminal = Terminal::new(TestBackend::new(130, 20)).unwrap();
        terminal.draw(|frame| picker.draw(frame)).unwrap();
        let text: String = (0..20)
            .map(|y| {
                (0..130)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("▶ local ●"), "{text}");
        assert!(text.contains("my-work"), "{text}");
        // Each kind has its section, the local branches last, and the
        // selection is on the first branch, not on its heading.
        let at = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle}: {text}"))
        };
        assert!(at("│Merge requests") < at("  !7"), "{text}");
        assert!(at("  !7") < at("│Local branches"), "{text}");
        assert!(at("│Local branches") < at("▶ local ●"), "{text}");
        assert!(at("▶ local ●") < at("  local         built-on-7"), "{text}");
        let lines: Vec<&str> = text.lines().collect();
        let heading = lines
            .iter()
            .position(|line| line.starts_with("│Local branches"))
            .unwrap();
        assert_eq!(lines[heading - 1].trim_matches(['│', ' ']), "", "{text}");
        // A branch built on a change stays with the branches and names it.
        assert!(text.contains("↑ !7"), "{text}");
        assert!(text.contains("you"), "{text}");
        assert!(text.contains("+40 −2"), "{text}");
        assert!(text.contains("  !7"), "{text}");
        assert!(text.contains(" local · my-work "), "{text}");
        assert!(text.contains("│ /work/my-work"), "{text}");
        assert!(text.contains("• feat: one"), "{text}");
        assert!(text.contains("● my-work opened 19 Oct"), "{text}");
        assert!(!text.contains("!0"), "{text}");
    }

    /// A scan replaces the project's local branches and leaves the host's
    /// changes alone, a list from the host does the opposite, and a branch
    /// the host now lists a change for stops being a local one.
    #[test]
    fn local_branches_and_the_hosts_list_are_refreshed_apart() {
        let project = Project {
            repo: PathBuf::from("/r"),
            forge: Forge::Gitlab,
            host: "gitlab.com".into(),
            path: "group/project".into(),
            default_branch: "main".into(),
        };
        let branches = |picker: &Picker| -> Vec<String> {
            let mut names: Vec<String> = picker.items.iter().map(label).collect();
            names.sort();
            names
        };
        let mut picker = picker_of(vec![hosted(1, "a"), local("b"), local("c")]);
        picker.selected = picker
            .items
            .iter()
            .position(|mr| mr.source_branch == "b")
            .unwrap();
        let (sender, receiver) = mpsc::channel();
        picker.fetches = Some(receiver);

        let send = |stage: FetchStage| sender.send((project.clone(), Ok(stage))).unwrap();
        send(FetchStage::Local(vec![local("b"), local("d")]));
        picker.receive();
        assert_eq!(branches(&picker), ["!1", "b", "d"]);
        // The selection stays on the same branch, though it has no number.
        assert_eq!(picker.items[picker.selected].source_branch, "b");

        send(FetchStage::Listed(vec![hosted(1, "a"), hosted(2, "b")]));
        picker.receive();
        assert_eq!(branches(&picker), ["!1", "!2", "d"]);
        // The local branch comes last, in its own section.
        assert_eq!(label(&picker.items[2]), "d");
    }

    #[test]
    fn markdown_renders_headings_bullets_and_inline_markup() {
        let lines = render_markdown(
            "## Why\n\n\n- see `code` and **bold** [here](http://x)\n```\nraw\n```\n",
        );
        let texts: Vec<String> = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.to_string())
                    .collect()
            })
            .collect();
        assert_eq!(
            texts,
            vec![" Why", "", "  • see code and bold here", "   raw"]
        );
    }
}
