//! Git in the program: the status of the active panel's repository, read on a thread, so that a
//! large repository never holds up the user, and the Git panel. Drawing is in `draw_git`.

use crate::app::{App, DOUBLE_CLICK, Effect};
use crate::archives::Unpacked;
use crate::commands::{self, Action};
use crate::dialog::{Button, Choice, Dialog, Reply, button};
use crate::git_tree::{Folder, Node, tree};
use crate::input::TextInput;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton};
use ratatui::layout::{Position, Rect};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};
use tfm_core::config;
use tfm_core::git::history::{self, Commit};
use tfm_core::git::pulls::{self, PullRequest, Pulls};
use tfm_core::git::{self, Change, Changed, Head, Problem, Section, Status, Upstream};
use tfm_core::panel::display;
use tfm_core::sftp::address;

const NO_BRANCH: &str = "You are not on a branch";
pub const NO_GIT: &str = "Git isn't installed";
const INTERVAL: Duration = Duration::from_secs(2);
/// How often to ask the remote while the panel is open.
const FETCH_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// How often to ask GitHub for pull requests while the panel is open.
const PULLS_INTERVAL: Duration = Duration::from_secs(60);
/// How old the last answer must be to ask again when the panel is opened.
const FETCH_AGAIN: Duration = Duration::from_secs(60);

type Answer = Result<Option<Status>, Problem>;

/// A status that is being read. Dropping it only forgets about the result.
struct Query {
    started: Instant,
    result: Receiver<Answer>,
}

/// Asking the remote what is new.
struct Fetch {
    result: Receiver<Result<(), Problem>>,
    cancel: Arc<AtomicBool>,
}

/// What reaches out of tfm, so that tests can replace it.
#[derive(Clone, Copy)]
pub struct Tools {
    /// How long to wait for git before letting the user go on.
    pub patience: Duration,
    pub pulls: fn(&Path) -> Pulls,
    /// Opens a page in the browser.
    pub open: fn(&mut App, &str),
}

impl Default for Tools {
    fn default() -> Tools {
        Tools {
            patience: Duration::from_millis(100),
            pulls: pulls::pulls,
            open: |app, url| app.open_in_application(Path::new(url)),
        }
    }
}

/// Something that the user asked git for. Usually it takes no time.
struct Work {
    job: Job,
    result: Receiver<Result<Vec<u8>, Problem>>,
    cancel: Arc<AtomicBool>,
}

enum Job {
    /// Show the answer in the viewer, under this name.
    Patch(PathBuf),
    /// Stage or unstage files, with the row of the cursor.
    Stage(Section, Vec<Changed>, Row),
}

impl Drop for Work {
    /// Nobody waits for a patch any more, but staging may go on.
    fn drop(&mut self) {
        if matches!(self.job, Job::Patch(_)) {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// What the history and pull requests depend on: the branch, its commit and how it compares with its upstream.
type Point = (Head, Option<String>, Upstream, Option<String>);

fn point(status: &Status) -> Point {
    let Status { head, oid, upstream, upstream_oid, .. } = status;
    (head.clone(), oid.clone(), *upstream, upstream_oid.clone())
}

/// What the servers said about a repository, and when they were asked.
#[derive(Default)]
struct Online {
    fetch: Option<Fetch>,
    /// When the last fetch began. None: fetch as soon as the panel is open.
    fetched: Option<Instant>,
    fetch_failed: bool,
    pulls: Option<Pulls>,
    pulls_query: Option<Receiver<Pulls>>,
    /// When the last reading of the pull requests began. None: read them as soon as the panel is
    /// open.
    pulls_read: Option<Instant>,
    /// What the branch was then. When it changes, someone may have pushed.
    pulls_of: Option<Point>,
}

impl Online {
    /// Called when the user leaves the repository. Nobody needs its fetch now, but on Windows, git
    /// couldn't remove its locks.
    fn leave(&mut self) {
        if !cfg!(windows)
            && let Some(fetch) = self.fetch.take()
        {
            fetch.cancel.store(true, Ordering::Relaxed);
            self.fetched = None;
        }
    }
}

#[derive(Default)]
pub struct Git {
    /// The panel's folder, and the repository that it is in.
    folder: Option<PathBuf>,
    repository: Option<PathBuf>,
    /// Always of `repository`.
    status: Option<Status>,
    problem: Option<Problem>,
    query: Option<Query>,
    /// Something changed after the query was started.
    again: bool,
    /// When to look next. None: now.
    due: Option<Instant>,
    online: Online,
    /// The same for the repositories that the user left, so that returning doesn't ask again.
    left: HashMap<PathBuf, Online>,
    history: Option<Result<Vec<Commit>, Problem>>,
    history_query: Option<Receiver<Result<Vec<Commit>, Problem>>>,
    /// What the history was last read for. None: read it as soon as the panel is open.
    history_of: Option<Point>,
    pub tools: Tools,
    work: Option<Work>,
    /// The user went to the panel, or used it for more than looking.
    pub engaged: bool,
    /// The repositories in which that happened. Only there tfm fetches by itself, because the
    /// settings of a repository can name programs that a fetch runs, and just entering a folder
    /// must not run them.
    trusted: HashSet<PathBuf>,
    /// Whether changed files are shown as a flat list instead of a tree.
    pub flat: bool,
    /// Folders of the tree whose files aren't shown.
    folded: HashSet<(Section, PathBuf)>,
    /// What was typed for the next commit, for each repository.
    messages: HashMap<PathBuf, TextInput>,
}

/// Something in the Git panel that the cursor can be on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Message,
    Buttons,
    Folder(Section, PathBuf),
    File(Section, PathBuf),
    /// A pull request, by its number.
    Pull(u64),
    /// A commit, by its id.
    Commit(String),
}

/// The parts of the panel that ← and → go between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// The message and the buttons.
    Top,
    Files(Section),
    Pulls,
    History,
}

impl Row {
    fn part(&self) -> Part {
        match self {
            Row::Message | Row::Buttons => Part::Top,
            Row::Folder(section, _) | Row::File(section, _) => Part::Files(*section),
            Row::Pull(_) => Part::Pulls,
            Row::Commit(_) => Part::History,
        }
    }
}

/// A line of the lists in the Git panel.
pub enum Item<'a> {
    Rule(String),
    Folder(Section, Folder),
    /// With the lines of the tree before it. None: in the flat list.
    File(Section, &'a Changed, Option<String>),
    Pull(&'a PullRequest),
    Commit(&'a Commit),
    Note(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitButton {
    Commit,
    Pull,
    Push,
}

pub const BUTTONS: [GitButton; 3] = [GitButton::Commit, GitButton::Pull, GitButton::Push];

/// What can be clicked in the panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Row(Row),
    Button(GitButton),
    /// Switches between the tree and the flat list.
    Layout,
}

/// The Git panel, shown instead of the other panel.
pub struct GitView {
    /// Whether it has the keyboard.
    pub focused: bool,
    pub cursor: Row,
    /// Which row that was, for when it goes away.
    position: usize,
    pub button: GitButton,
    /// First visible line of the lists; kept up to date by drawing.
    pub top: usize,
    pub area: Rect,
    /// Where things are on the screen; kept up to date by drawing.
    pub places: Vec<(Rect, Target)>,
    last_click: Option<(Instant, Target)>,
}

impl Default for GitView {
    fn default() -> GitView {
        GitView {
            focused: true,
            cursor: Row::Message,
            position: 0,
            button: GitButton::Commit,
            top: 0,
            area: Rect::default(),
            places: Vec::new(),
            last_click: None,
        }
    }
}

impl GitView {
    fn go_to(&mut self, rows: &[Row], position: usize) {
        if let Some(row) = rows.get(position.min(rows.len().saturating_sub(1))) {
            self.cursor = row.clone();
            self.settle(rows);
        }
    }

    /// Keeps the cursor on its row. If that is gone, the nearest one in the same part gets the
    /// cursor, or else the start of the part that is now in its place.
    fn settle(&mut self, rows: &[Row]) {
        match rows.iter().position(|r| *r == self.cursor) {
            Some(position) => self.position = position,
            None if rows.is_empty() => {}
            None => {
                let start = |part: Part| rows.iter().position(|r| r.part() == part);
                let part = self.cursor.part();
                let position = self.position.min(rows.len() - 1);
                let to = match start(part) {
                    Some(first) => {
                        let last = rows.iter().rposition(|r| r.part() == part).unwrap_or(first);
                        position.clamp(first, last)
                    }
                    None if rows[position].part() == Part::Top => position,
                    None => start(rows[position].part()).unwrap_or(position),
                };
                self.go_to(rows, to);
            }
        }
    }
}

impl Item<'_> {
    pub fn row(&self) -> Option<Row> {
        match self {
            Item::Folder(section, folder) => Some(Row::Folder(*section, folder.path.clone())),
            Item::File(section, file, _) => Some(Row::File(*section, file.path.clone())),
            Item::Pull(pull) => Some(Row::Pull(pull.number)),
            Item::Commit(commit) => Some(Row::Commit(commit.id.clone())),
            Item::Rule(_) | Item::Note(_) => None,
        }
    }
}

/// The first line of what a program said.
fn note(text: &str) -> Item<'static> {
    Item::Note(display(text.lines().next().unwrap_or_default().as_ref()))
}

impl Git {
    /// The status of the active panel's repository, as soon as it is known.
    pub fn status(&self) -> Option<&Status> {
        self.status.as_ref()
    }

    /// Reads the status again, because something may have changed.
    pub fn refresh(&mut self) {
        self.again = self.query.is_some();
        self.due = None;
    }

    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    /// The message for the next commit in this repository.
    pub fn message(&mut self) -> &mut TextInput {
        self.messages.entry(self.repository.clone().unwrap_or_default()).or_default()
    }

    /// The lists of the Git panel.
    pub fn items(&self) -> Vec<Item<'_>> {
        let Some(status) = &self.status else { return Vec::new() };
        let mut items = Vec::new();
        let sections = [
            (Section::Conflicts, "Conflicts"),
            (Section::Staged, "Staged"),
            (Section::Changes, "Changes"),
        ];
        for (section, name) in sections {
            let files = status.section(section);
            if !files.is_empty() {
                items.push(Item::Rule(format!("{name} {}", files.len())));
                if self.flat {
                    items.extend(files.iter().map(|f| Item::File(section, f, None)));
                    continue;
                }
                let is_folded = |f: &Path| self.folded.contains(&(section, f.to_path_buf()));
                items.extend(tree(files, &is_folded).into_iter().map(|node| match node {
                    Node::Folder(folder) => Item::Folder(section, folder),
                    Node::File(file, lines) => Item::File(section, file, Some(lines)),
                }));
            }
        }
        if items.is_empty() {
            items.extend([Item::Rule("Changes".into()), note("No changes")]);
        }
        self.add_pulls(&mut items);
        items.push(Item::Rule("History".into()));
        match &self.history {
            None => items.push(note("Reading…")),
            Some(Err(problem)) => items.push(note(&describe(problem))),
            Some(Ok(commits)) if commits.is_empty() => items.push(note("No commits yet")),
            Some(Ok(commits)) => items.extend(commits.iter().map(Item::Commit)),
        }
        items
    }

    fn add_pulls<'a>(&'a self, items: &mut Vec<Item<'a>>) {
        let text = match &self.online.pulls {
            None | Some(Pulls::NotGitHub) => return,
            Some(Pulls::Open(list)) if !list.is_empty() => {
                items.push(Item::Rule(format!("Pull requests {}", list.len())));
                return items.extend(list.iter().map(Item::Pull));
            }
            Some(Pulls::Open(_)) => "None are open",
            Some(Pulls::NoGh) => "Install gh to see pull requests",
            Some(Pulls::SignedOut) => "Run gh auth login to see pull requests",
            Some(Pulls::Failed(text)) => text,
        };
        items.extend([Item::Rule("Pull requests".into()), note(text)]);
    }

    /// The pull requests, as soon as they are known.
    #[cfg(test)]
    pub fn pulls(&self) -> Option<&Pulls> {
        self.online.pulls.as_ref()
    }

    #[cfg(test)]
    pub fn history(&self) -> Option<&[Commit]> {
        self.history.as_ref()?.as_deref().ok()
    }

    /// As if the pull requests had been read longer ago.
    #[cfg(test)]
    pub fn age_pulls(&mut self, by: Duration) {
        self.online.pulls_read = self.online.pulls_read.and_then(|t| t.checked_sub(by));
    }

    fn update_pulls(&mut self) {
        if let Some(query) = &self.online.pulls_query {
            self.online.pulls = Some(match query.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Pulls::Failed("gh gave no answer".into()),
                Ok(pulls) => pulls,
            });
            self.online.pulls_query = None;
        }
        let Some(status) = &self.status else { return };
        let (root, point) = (status.root.clone(), point(status));
        let recent = self.online.pulls_read.is_some_and(|t| t.elapsed() < PULLS_INTERVAL);
        if recent && self.online.pulls_of.as_ref() == Some(&point) {
            return;
        }
        let (sender, result) = mpsc::channel();
        let read = self.tools.pulls;
        thread::spawn(move || {
            // Nobody listens any more if the user went to another repository.
            let _ = sender.send(read(&root));
        });
        self.online.pulls_read = Some(Instant::now());
        self.online.pulls_of = Some(point);
        self.online.pulls_query = Some(result);
    }

    /// Reads the history again when the branch or its upstream changes. The old one stays until
    /// then.
    fn update_history(&mut self) {
        if let Some(query) = &self.history_query {
            self.history = Some(match query.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    Err(Problem::Failed("Git gave no answer".into()))
                }
                Ok(history) => history,
            });
            self.history_query = None;
        }
        let Some(status) = &self.status else { return };
        let point = point(status);
        if self.history_of.as_ref() == Some(&point) {
            return;
        }
        let (sender, result) = mpsc::channel();
        let status = status.clone();
        thread::spawn(move || {
            // Nobody listens any more if the user went to another repository.
            let _ = sender.send(history::history(&status));
        });
        self.history_of = Some(point);
        self.history_query = Some(result);
    }

    fn rows(&self) -> Vec<Row> {
        if self.status.is_none() {
            return Vec::new();
        }
        let items = self.items();
        [Row::Message, Row::Buttons].into_iter().chain(items.iter().filter_map(Item::row)).collect()
    }

    pub fn fetch_failed(&self) -> bool {
        self.online.fetch_failed
    }

    pub fn fetch_soon(&mut self) {
        self.online.fetched = None;
    }

    /// Asks the remote from time to time what is new, so that the number of commits to pull is
    /// right.
    fn update_fetch(&mut self) {
        if let Some(fetch) = &self.online.fetch {
            let result = match fetch.result.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err(Problem::Failed(String::new())),
                Ok(result) => result,
            };
            self.online.fetch = None;
            self.online.fetch_failed = result.is_err();
            self.refresh();
        }
        let Some(root) = self.status.as_ref().map(|s| s.root.clone()) else { return };
        if !self.repository.as_ref().is_some_and(|r| self.trusted.contains(r)) {
            return;
        }
        if self.online.fetched.is_some_and(|t| t.elapsed() < FETCH_INTERVAL) {
            return;
        }
        let (sender, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        thread::spawn(move || {
            // Nobody listens any more if the user went to another repository.
            let _ = sender.send(git::fetch(&root, &cancelled));
        });
        self.online.fetched = Some(Instant::now());
        self.online.fetch = Some(Fetch { result, cancel });
    }

    /// Ends a fetch, so that it isn't in the way of a command of the user. Not on Windows, where
    /// git couldn't remove its locks.
    fn stop_fetch(&mut self) {
        if let Some(fetch) = &self.online.fetch
            && !cfg!(windows)
        {
            fetch.cancel.store(true, Ordering::Relaxed);
            let _ = fetch.result.recv_timeout(Duration::from_secs(2));
            self.online.fetch = None;
            self.online.fetched = None;
        }
    }

    pub fn is_busy(&self) -> bool {
        self.query.is_some() || self.history_query.is_some() || self.work.is_some()
    }

    /// Forgets everything that is known about another repository.
    fn follow(&mut self, folder: Option<&Path>) {
        self.folder = folder.map(Path::to_path_buf);
        // Git goes by the real place of a folder, not by the link that led there. On Windows, the
        // real place would come in a form that programs can't use as their folder.
        let real = |f: &Path| if cfg!(windows) { Some(f.into()) } else { f.canonicalize().ok() };
        let real = folder.and_then(real);
        let repository = real.as_deref().and_then(git::find_repository).map(Path::to_path_buf);
        if repository != self.repository {
            let messages = std::mem::take(&mut self.messages);
            let (folder, flat, tools) = (self.folder.take(), self.flat, self.tools);
            let trusted = std::mem::take(&mut self.trusted);
            let engaged = self.engaged;
            let mut left = std::mem::take(&mut self.left);
            if let Some(old) = self.repository.take() {
                self.online.leave();
                left.insert(old, std::mem::take(&mut self.online));
            }
            let online = repository.as_ref().and_then(|r| left.remove(r)).unwrap_or_default();
            *self = Git {
                folder,
                repository,
                messages,
                flat,
                tools,
                trusted,
                engaged,
                online,
                left,
                ..Git::default()
            };
        }
    }

    fn collect(&mut self) {
        let Some(query) = &self.query else { return };
        let answer = match query.result.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(Problem::Failed("Git gave no answer".into())),
        };
        // Large repositories are read less often, to take at most 5% of the time.
        let pause = INTERVAL.max(query.started.elapsed() * 20);
        self.due = (!self.again).then(|| Instant::now() + pause);
        self.again = false;
        self.query = None;
        (self.status, self.problem) = match answer {
            Ok(status) => (status, None),
            Err(problem) => (None, Some(problem)),
        };
    }

    fn update(&mut self, folder: Option<&Path>) {
        let due = self.due.is_none_or(|due| Instant::now() >= due);
        // Also from time to time, because a repository can come and go.
        if self.folder.as_deref() != folder || (due && self.query.is_none()) {
            self.follow(folder);
        }
        self.collect();
        let due = self.due.is_none_or(|due| Instant::now() >= due);
        if self.query.is_some() || !due {
            return;
        }
        let Some(repository) = self.repository.clone() else {
            self.due = Some(Instant::now() + INTERVAL);
            return;
        };
        let (sender, result) = mpsc::channel();
        thread::spawn(move || {
            // Nobody listens any more if the user went to another repository.
            let _ = sender.send(git::status(&repository));
        });
        self.query = Some(Query { started: Instant::now(), result });
    }
}

fn describe(problem: &Problem) -> String {
    match problem {
        Problem::NoGit => NO_GIT.into(),
        Problem::Failed(text) => text.clone(),
    }
}

/// A commit's id as people write it.
fn short(id: &str) -> &str {
    id.get(..7).unwrap_or(id)
}

impl App {
    pub(crate) fn poll_git(&mut self) {
        let folder = self.panel().path();
        let on_disk = !address::is_remote(folder) && !self.in_archive();
        let folder = on_disk.then(|| folder.to_path_buf());
        self.git.update(folder.as_deref());
        if std::mem::take(&mut self.git.engaged) {
            self.git.trusted.extend(self.git.repository.clone());
        }
        self.poll_git_work();
        if let Some(view) = &mut self.git_view {
            self.git.update_fetch();
            self.git.update_pulls();
            self.git.update_history();
            view.settle(&self.git.rows());
        }
    }

    /// Whether the Git panel has the keyboard.
    pub fn git_focused(&self) -> bool {
        self.git_view.as_ref().is_some_and(|v| v.focused)
    }

    /// Whether typing goes into the message for the next commit.
    pub fn types_message(&self) -> bool {
        self.git.status.is_some()
            && self.git_view.as_ref().is_some_and(|v| v.focused && v.cursor == Row::Message)
    }

    pub fn toggle_git_panel(&mut self) {
        self.preview = None;
        if self.git.online.fetched.is_some_and(|t| t.elapsed() > FETCH_AGAIN) {
            self.git.fetch_soon();
        }
        // The status doesn't tell about new tags and other branches.
        self.git.history_of = None;
        self.git.engaged = true;
        self.git_view = if self.git_view.is_some() { None } else { Some(GitView::default()) };
    }

    /// Reads everything in the Git panel again, also from the servers.
    pub fn refresh_git(&mut self) {
        self.git.refresh();
        self.git.engaged = true;
        self.git.fetch_soon();
        self.git.online.pulls_read = None;
        self.git.history_of = None;
        self.notice = Some("Refreshing".into());
    }

    pub fn switch_git_layout(&mut self) {
        self.git.flat = !self.git.flat;
        let rows = self.git.rows();
        if let Some(view) = &mut self.git_view {
            // From a folder to its first file.
            if let Row::Folder(section, folder) = &view.cursor {
                let inside = |r: &&Row| matches!(r, Row::File(s, f) if s == section && f.starts_with(folder));
                if let Some(row) = rows.iter().find(inside) {
                    view.cursor = row.clone();
                }
            }
            view.settle(&rows);
        }
        let tree = !self.git.flat;
        // Without a file for the settings, it lasts until tfm quits.
        if self.config.is_some()
            && let Err(text) = self.save(|path| config::save_git_tree(path, tree))
        {
            self.message("Error", text);
        }
    }

    /// The changed files that the cursor is on: one, or all in a folder.
    fn chosen_files(&self) -> Option<(Section, PathBuf, Vec<Changed>)> {
        let status = self.git.status()?;
        let (section, files): (_, Vec<_>) = match &self.git_view.as_ref()?.cursor {
            Row::Message | Row::Buttons | Row::Pull(_) | Row::Commit(_) => return None,
            Row::File(section, path) => {
                (*section, status.section(*section).iter().filter(|f| f.path == *path).collect())
            }
            Row::Folder(section, path) => {
                let files = status.section(*section).iter();
                (*section, files.filter(|f| f.path.starts_with(path)).collect())
            }
        };
        let files: Vec<Changed> = files.into_iter().cloned().collect();
        (!files.is_empty()).then(|| (section, status.root.clone(), files))
    }

    /// The changed file under the cursor.
    fn changed_file(&self) -> Option<(Section, PathBuf, Changed)> {
        let Row::File(section, path) = &self.git_view.as_ref()?.cursor else { return None };
        let status = self.git.status()?;
        let file = status.section(*section).iter().find(|f| f.path == *path)?;
        Some((*section, status.root.clone(), file.clone()))
    }

    /// A key while the Git panel has the keyboard.
    pub fn git_key(&mut self, key: KeyEvent) -> Option<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if key.code == KeyCode::Tab && !ctrl {
            if let Some(view) = &mut self.git_view {
                view.focused = false;
            }
            return None;
        }
        if key.code == KeyCode::Esc && self.stop_git_work() {
            return None;
        }
        // Renames in the file panels, which has no use here.
        if ctrl && !alt && matches!(key.code, KeyCode::Char('r' | 'R')) {
            self.refresh_git();
            return None;
        }
        let up_or_down =
            matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown);
        let types = self.types_message();
        if types && !up_or_down && self.git.message().key(key) {
            return None;
        }
        if let Some(action) = commands::find(key) {
            return self.act(action);
        }
        let empty = self.command.is_empty();
        match key.code {
            KeyCode::Char(_) if alt && !ctrl => self.refuse_file_action(),
            KeyCode::Char(_) if ctrl && !alt => {}
            KeyCode::Enter if types || empty => return self.git_enter(),
            KeyCode::Enter => return self.run_command_line(),
            KeyCode::Char(' ') if empty => self.toggle_staged(),
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                self.move_git_cursor(key.code);
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End if empty => {
                self.move_git_cursor(key.code);
            }
            _ => {
                self.command.key(key);
            }
        }
        None
    }

    fn move_git_cursor(&mut self, code: KeyCode) {
        let rows = self.git.rows();
        let Some(view) = &mut self.git_view else { return };
        view.settle(&rows);
        let at = view.position;
        let page = usize::from(view.area.height.max(7)) - 6;
        let to = match code {
            KeyCode::Left | KeyCode::Right if view.cursor == Row::Buttons => {
                let i = BUTTONS.iter().position(|b| *b == view.button).unwrap_or(0);
                let i = if code == KeyCode::Left { i.saturating_sub(1) } else { i + 1 };
                view.button = BUTTONS[i.min(BUTTONS.len() - 1)];
                return;
            }
            KeyCode::Up => at.saturating_sub(1),
            KeyCode::Down => at + 1,
            KeyCode::PageUp => at.saturating_sub(page),
            KeyCode::PageDown => at + page,
            KeyCode::Home => 0,
            KeyCode::End => usize::MAX,
            // To the start of the next section, or of the previous one.
            KeyCode::Right => {
                let here = view.cursor.part();
                (at..rows.len()).find(|i| rows[*i].part() != here).unwrap_or(at)
            }
            KeyCode::Left => {
                let here = view.cursor.part();
                match (0..at).rev().find(|i| rows[*i].part() != here) {
                    Some(i) if rows[i].part() != Part::Top => {
                        let first = rows.iter().position(|r| r.part() == rows[i].part());
                        first.unwrap_or(at)
                    }
                    Some(i) => i,
                    None => at,
                }
            }
            _ => return,
        };
        view.go_to(&rows, to);
    }

    fn git_enter(&mut self) -> Option<Effect> {
        let row = self.git_view.as_ref()?.cursor.clone();
        // Two git commands at once could get in each other's way.
        if row.part() == Part::Top && self.refuse_while_working() {
            return None;
        }
        match row {
            Row::Message => self.git_commit(),
            Row::Buttons => match self.git_view.as_ref()?.button {
                GitButton::Commit => self.git_commit(),
                GitButton::Pull => self.git_pull(),
                GitButton::Push => self.git_push(),
            },
            Row::File(..) => {
                self.show_changes();
                None
            }
            Row::Folder(section, path) => {
                let folder = (section, path);
                if !self.git.folded.remove(&folder) {
                    self.git.folded.insert(folder);
                }
                None
            }
            Row::Pull(number) => {
                if let Some(Pulls::Open(list)) = &self.git.online.pulls
                    && let Some(url) =
                        list.iter().find(|p| p.number == number).map(|p| p.url.clone())
                {
                    (self.git.tools.open)(self, &url);
                }
                None
            }
            Row::Commit(id) => {
                let root = self.git.status()?.root.clone();
                let job = Job::Patch(short(&id).into());
                self.start_git_work(job, move |cancel| history::show(&root, &id, cancel));
                None
            }
        }
    }

    fn git_commit(&mut self) -> Option<Effect> {
        let root = self.git.status()?.root.clone();
        // Read again, because something may have been staged a moment ago.
        let status = match git::status(&root) {
            Ok(status) => status?,
            Err(problem) => {
                self.git_problem(&problem);
                return None;
            }
        };
        if !status.conflicts.is_empty() {
            self.notice = Some("Resolve the conflicts first".into());
        } else if !status.staged.is_empty() || git::is_merging(&root) {
            return self.commit(false);
        } else if status.changes.is_empty() {
            self.notice = Some("Nothing to commit".into());
        } else {
            let what = match status.changes.len() {
                1 => "the only change".into(),
                n => format!("all {n} changes"),
            };
            let question = format!("Nothing is staged. Commit {what}?");
            self.ask_git("Commit", question, button("Commit all", 'a', Reply::GitCommitAll));
        }
        None
    }

    fn ask_git(&mut self, title: &str, question: String, yes: Button) {
        self.dialog = Some(Dialog::Choice(Choice {
            title: title.into(),
            lines: vec![question],
            buttons: vec![yes, button("Cancel", 'c', Reply::Close)],
            focus: 0,
            vertical: false,
            danger: false,
        }));
    }

    pub fn commit(&mut self, all: bool) -> Option<Effect> {
        let root = self.git.status()?.root.clone();
        let commands = git::commit_commands(&root, self.git.message().text(), all);
        self.git_effect("git commit".into(), commands, GitButton::Commit)
    }

    fn git_effect(
        &mut self,
        title: String,
        commands: Result<Vec<Command>, Problem>,
        button: GitButton,
    ) -> Option<Effect> {
        match commands {
            Ok(commands) => {
                self.git.stop_fetch();
                Some(Effect::Git { title, commands, button })
            }
            Err(problem) => {
                self.git_problem(&problem);
                None
            }
        }
    }

    fn git_pull(&mut self) -> Option<Effect> {
        let status = self.git.status()?;
        self.notice = match (&status.head, status.upstream) {
            (Head::Detached(_), _) => Some(NO_BRANCH.into()),
            (_, Upstream::At { .. }) => {
                let command = git::pull_command(&status.root).map(|c| vec![c]);
                return self.git_effect("git pull".into(), command, GitButton::Pull);
            }
            _ => Some("The branch has no upstream to pull from".into()),
        };
        None
    }

    fn git_push(&mut self) -> Option<Effect> {
        let status = self.git.status()?;
        let Head::Branch(branch) = &status.head else {
            self.notice = Some(NO_BRANCH.into());
            return None;
        };
        if status.unborn() {
            self.notice = Some("There is no commit to push yet".into());
            return None;
        }
        if matches!(status.upstream, Upstream::At { .. }) {
            let command = git::push_command(&status.root, None).map(|c| vec![c]);
            return self.git_effect("git push".into(), command, GitButton::Push);
        }
        let remotes = match git::remotes(&status.root) {
            Ok(remotes) => remotes,
            Err(problem) => {
                self.git_problem(&problem);
                return None;
            }
        };
        let remote = remotes.iter().find(|r| *r == "origin").or(match &remotes[..] {
            [only] => Some(only),
            _ => None,
        });
        if let Some(remote) = remote {
            let question = format!("Publish the branch {branch} to {remote}?");
            let yes = button("Publish", 'p', Reply::GitPublish(remote.clone()));
            self.ask_git("Push", question, yes);
        } else {
            self.notice = Some(match remotes.is_empty() {
                true => "This repository has no remote".into(),
                false => "Push from the command line: there is no remote named origin".into(),
            });
        }
        None
    }

    pub fn publish(&mut self, remote: &str) -> Option<Effect> {
        let command = git::push_command(&self.git.status()?.root, Some(remote)).map(|c| vec![c]);
        let title = format!("git push --set-upstream {remote} HEAD");
        self.git_effect(title, command, GitButton::Push)
    }

    /// Called when the commands of [`Effect::Git`] are done.
    pub fn git_finished(&mut self, button: GitButton, ok: bool) {
        if !ok {
            return;
        }
        let done = match button {
            GitButton::Commit => {
                self.git.message().set("");
                "Committed"
            }
            GitButton::Pull => "Pulled",
            GitButton::Push => {
                // The checks of a pull request start again.
                self.git.online.pulls_read = None;
                "Pushed"
            }
        };
        self.notice = Some(done.into());
    }

    /// What a command does while the Git panel has the keyboard. None: the same as always.
    ///
    /// Commands for the file under the cursor must not reach the one in the file panel, which the
    /// user isn't looking at.
    pub fn git_action(&mut self, action: Action) -> Option<Option<Effect>> {
        match action {
            Action::Select => self.toggle_staged(),
            // There is nothing else to sort here.
            Action::SortMenu => self.switch_git_layout(),
            Action::View => {
                if let Some(file) = self.file_on_disk() {
                    self.view_file(&file, file.clone(), None);
                }
            }
            Action::Edit => return Some(self.edit_changed_file()),
            Action::Copy
            | Action::Move
            | Action::Rename
            | Action::Link
            | Action::MakeDir
            | Action::Trash
            | Action::Delete
            | Action::Mask
            | Action::Properties
            | Action::QuickFind
            | Action::Sort(_)
            | Action::InsertName
            | Action::InsertPath => self.refuse_file_action(),
            _ => return None,
        }
        Some(None)
    }

    fn refuse_file_action(&mut self) {
        self.notice = Some("This works in the file panels. Tab goes there".into());
    }

    /// The changed file under the cursor, unless it is gone.
    fn file_on_disk(&mut self) -> Option<PathBuf> {
        let Some((_, root, file)) = self.changed_file() else {
            self.notice = Some("Choose a changed file first".into());
            return None;
        };
        let path = root.join(&file.path);
        if path.symlink_metadata().is_err() {
            self.notice = Some("The file is deleted".into());
            return None;
        }
        Some(path)
    }

    fn edit_changed_file(&mut self) -> Option<Effect> {
        let path = self.file_on_disk()?;
        let mut command = self.platform.editor_command(&path);
        command.current_dir(path.parent()?);
        Some(Effect::Edit(command))
    }

    fn show_changes(&mut self) {
        let Some((section, root, file)) = self.changed_file() else { return };
        if file.change == Change::New {
            let path = root.join(&file.path);
            return self.view_file(&path, path.clone(), None);
        }
        let job = Job::Patch(file.path.clone());
        self.start_git_work(job, move |cancel| git::diff(&root, &file, section, cancel));
    }

    /// Runs something on a thread. If it takes long, the user can go on or stop it.
    fn start_git_work(
        &mut self,
        job: Job,
        run: impl FnOnce(&AtomicBool) -> Result<Vec<u8>, Problem> + Send + 'static,
    ) {
        if self.refuse_while_working() {
            return;
        }
        let (sender, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        thread::spawn(move || {
            // Nobody listens any more if the user went to another repository.
            let _ = sender.send(run(&cancelled));
        });
        let work = Work { job, result, cancel };
        match work.result.recv_timeout(self.git.tools.patience) {
            Err(RecvTimeoutError::Timeout) => {
                self.git.work = Some(work);
                self.notice = Some("Git is working. Esc stops it".into());
            }
            answer => self.finish_git_work(&work, answer.ok(), true),
        }
    }

    fn poll_git_work(&mut self) {
        let Some(work) = &self.git.work else { return };
        let answer = match work.result.try_recv() {
            Err(TryRecvError::Empty) => return,
            answer => answer.ok(),
        };
        if let Some(work) = self.git.work.take() {
            self.finish_git_work(&work, answer, false);
        }
    }

    /// `at_once`: the user has done nothing else since.
    fn finish_git_work(
        &mut self,
        work: &Work,
        answer: Option<Result<Vec<u8>, Problem>>,
        at_once: bool,
    ) {
        let answer = answer.unwrap_or(Err(Problem::Failed("Git gave no answer".into())));
        self.notice = None;
        match (answer, &work.job) {
            (Err(_), _) if work.cancel.load(Ordering::Relaxed) => {
                self.notice = Some("Stopped".into());
            }
            (Err(problem), _) => self.git_problem(&problem),
            (Ok(_), Job::Stage(section, files, row)) => self.after_staging(*section, files, row),
            // It must not cover what the user does by now.
            (Ok(_), Job::Patch(_))
                if !at_once
                    && (self.dialog.is_some() || self.viewer.is_some() || !self.git_focused()) => {}
            (Ok(patch), Job::Patch(_)) if patch.is_empty() => {
                self.notice = Some("No differences".into());
            }
            (Ok(patch), Job::Patch(name)) => self.view_patch(name, &patch),
        }
        self.git.refresh();
    }

    fn refuse_while_working(&mut self) -> bool {
        let working = self.git.work.is_some();
        if working {
            self.notice = Some("Git is still working. Esc stops it".into());
        }
        working
    }

    /// Returns whether there was something to stop.
    fn stop_git_work(&mut self) -> bool {
        let Some(work) = &self.git.work else { return false };
        if cfg!(windows) && matches!(work.job, Job::Stage(..)) {
            // Git couldn't remove its lock there.
            self.notice = Some("Staging can't be stopped on Windows".into());
        } else {
            work.cancel.store(true, Ordering::Relaxed);
        }
        true
    }

    /// Shows a patch in the viewer, under a name that says what it is about.
    fn view_patch(&mut self, name: &Path, patch: &[u8]) {
        let mut name = OsString::from(name);
        name.push(".diff");
        match Unpacked::temporary(name.into(), "changes.diff", patch) {
            Ok(copy) => {
                let (file, path) = (copy.file.clone(), copy.path.clone());
                self.view_file(&file, path, Some(copy));
            }
            Err(e) => self.message("Error", format!("No temporary file: {e}")),
        }
    }

    fn git_problem(&mut self, problem: &Problem) {
        self.message("Git", describe(problem));
    }

    /// Stages the file or folder under the cursor, or unstages it.
    fn toggle_staged(&mut self) {
        let Some((section, root, files)) = self.chosen_files() else { return };
        if self.refuse_while_working() {
            return;
        }
        if section == Section::Changes && files.iter().all(|f| f.only_inside) {
            self.notice = Some("Commit the changes inside the submodule first".into());
            return;
        }
        let unresolved = |f: &&Changed| git::has_conflict_markers(&root.join(&f.path));
        if section == Section::Conflicts
            && let Some(file) = files.iter().find(unresolved)
        {
            self.dialog = Some(Dialog::Choice(Choice {
                title: "Conflict markers".into(),
                lines: vec![
                    format!(
                        "{} still has the marks of a conflict.",
                        display(file.path.as_os_str())
                    ),
                    "Staging it tells Git that the conflict is resolved.".into(),
                ],
                buttons: vec![
                    button("Cancel", 'c', Reply::Close),
                    button("Stage anyway", 's', Reply::GitStage(root, section, files)),
                ],
                focus: 0,
                vertical: false,
                danger: true,
            }));
            return;
        }
        self.stage_or_unstage(root, section, files);
    }

    pub fn stage_or_unstage(&mut self, root: PathBuf, section: Section, files: Vec<Changed>) {
        let Some(view) = &self.git_view else { return };
        let job = Job::Stage(section, files.clone(), view.cursor.clone());
        self.start_git_work(job, move |cancel| {
            match section {
                Section::Staged => git::unstage(&root, &files, cancel),
                Section::Conflicts | Section::Changes => git::stage(&root, &files, cancel),
            }
            .map(|()| Vec::new())
        });
    }

    /// Goes on to the next file of the section, or the one before if this was the last.
    fn after_staging(&mut self, section: Section, files: &[Changed], row: &Row) {
        let rows = self.git.rows();
        // Not if the user moved on while it took long.
        if let Some(view) = self.git_view.as_mut().filter(|v| v.cursor == *row) {
            view.settle(&rows);
            // Not to a folder, where the same key would stage much more.
            let other = |i: &usize| match &rows[*i] {
                Row::File(s, path) => *s == section && files.iter().all(|f| f.path != *path),
                _ => false,
            };
            let after = (view.position..rows.len()).find(other);
            if let Some(i) = after.or_else(|| (0..view.position).rev().find(other)) {
                view.go_to(&rows, i);
            }
        }
    }

    /// A click in the Git panel.
    pub fn git_click(&mut self, mouse_button: MouseButton, at: Position) -> Option<Effect> {
        let view = self.git_view.as_mut()?;
        let last = view.last_click.take();
        let place = view.places.iter().find(|(area, _)| area.contains(at));
        let target = place.map(|(_, target)| target.clone())?;
        let again = last.is_some_and(|(time, t)| t == target && time.elapsed() < DOUBLE_CLICK);
        match &target {
            Target::Row(row) => {
                view.cursor = row.clone();
                view.settle(&self.git.rows());
                match mouse_button {
                    MouseButton::Left if again => return self.git_enter(),
                    MouseButton::Left => {
                        view.last_click = Some((Instant::now(), target));
                    }
                    MouseButton::Right => self.toggle_staged(),
                    MouseButton::Middle => {}
                }
            }
            Target::Button(button) if mouse_button == MouseButton::Left => {
                view.cursor = Row::Buttons;
                view.button = *button;
                view.last_click = Some((Instant::now(), target));
                // The second half of a double click must not press it again.
                if !again {
                    return self.git_enter();
                }
            }
            Target::Layout => self.switch_git_layout(),
            Target::Button(_) => {}
        }
        None
    }
}
