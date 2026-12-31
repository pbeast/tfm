//! Application state and what every key does. Knows nothing about drawing, and hands work that
//! needs the real terminal back to `main` as an [`Effect`].

use crate::archives::{Opening, Unpacked};
use crate::commands::{self, Action};
use crate::dialog::{
    Choice, Dialog, InputDialog, InputFocus, JobId, Pressed, ProgressFocus, Purpose, Reply,
    Settings, SettingsAction, SettingsFocus, button,
};
use crate::git::{Git, GitButton, GitView};
use crate::images::Images;
use crate::input::TextInput;
use crate::link::{LinkDialog, LinkFocus};
use crate::palette::{Palette, PaletteAction};
use crate::places::{Places, PlacesAction};
use crate::remote::{AfterConnecting, Remote};
use crate::transfer::{TransferAction, TransferDialog, zip_path};
use crate::updates::Updates;
use ratatui::crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect, Size};
use std::ffi::OsString;
use std::io;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tfm_core::config::{self, Config, Favorite};
use tfm_core::files::{Files, Listing, NAME_EXISTS, is_zip_name};
use tfm_core::mask::{Mask, MaskMode};
use tfm_core::ops::{
    self, Answer, Choices, Destination, Job, OpKind, Question, Request, Secret, Summary,
};
use tfm_core::panel::{Kind, Panel, SortKey, display};
use tfm_core::platform::{Platform, TRASH};
use tfm_core::preview::{Content, Preview};
use tfm_core::render::{self, Page, Rendering};
use tfm_core::sftp::address;
use tfm_core::svg::{self, Drawing};
use tfm_core::theme::{self, Theme};
use tfm_core::update::Version;
use tfm_core::viewer::{Search, Viewer};

const MIN_CHECK_INTERVAL: Duration = Duration::from_secs(1);
pub const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// Something only the owner of the terminal can do.
pub enum Effect {
    Quit,
    /// Quit, and then show a text on the normal screen.
    QuitWith(String),
    /// Run the command that updates tfm, and then look which version `program` has.
    Update {
        title: String,
        command: Command,
        program: PathBuf,
        version: Version,
    },
    /// Run a command on the normal screen and wait for a key.
    Run {
        title: String,
        command: Command,
    },
    /// Run git commands on the normal screen until one fails. Wait for a key only then.
    Git {
        title: String,
        commands: Vec<Command>,
        button: GitButton,
    },
    /// Run the editor, without waiting for a key afterwards.
    Edit(Command),
    ShowOutput,
}

pub struct PanelView {
    pub panel: Panel,
    /// First visible row; kept up to date by drawing.
    pub top: usize,
    /// Where the entries are on the screen; kept up to date by drawing.
    pub list: Rect,
    /// Where the sort order is on the screen, to click it; kept up to date by drawing.
    pub sort_label: Rect,
}

/// Selecting by dragging with the right button.
struct Drag {
    panel: usize,
    /// Whether it selects or deselects: whatever the first click did.
    select: bool,
    /// The last entry reached, by name, because rows shift when files come and go.
    last: OsString,
}

/// The preview shown instead of the other panel.
#[derive(Default)]
pub struct PreviewView {
    /// Set by the first tick after opening.
    pub preview: Option<Preview>,
    /// First visible line; drawing keeps it from going past the end.
    pub top: usize,
    /// The rendered view, which has its own position.
    pub page: Page,
    /// Whether the arrow keys scroll it.
    pub focused: bool,
    pub area: Rect,
    /// Space for a picture; kept up to date by drawing.
    pub room: Size,
}

pub struct RunningJob {
    pub id: JobId,
    pub job: Job,
    pub question: Option<Question>,
    pub cancelling: bool,
    /// Set if the copy is only needed to show a file from an archive.
    pub unpacked: Option<Unpacked>,
}

pub struct ViewerState {
    pub viewer: Viewer,
    /// The rendered view, if there is one for this type of file.
    pub rendering: Option<Rendering>,
    /// The same for an SVG file, which is shown as a picture.
    pub drawing: Option<svg::Rendering>,
    /// Space for the picture; kept up to date by drawing.
    pub room: Size,
    pub page: Page,
    pub path: PathBuf,
    pub last_search: String,
    /// Whether the last search found something, so that there may be more.
    pub has_match: bool,
    pub notice: Option<String>,
    /// The copy that is shown, for a file in an archive.
    _unpacked: Option<Unpacked>,
}

impl PreviewView {
    fn has_rendered(&self) -> bool {
        self.preview.as_ref().is_some_and(|p| p.document().is_some())
    }

    /// The picture of an SVG file, which can be shown instead of its source.
    fn has_drawing(&self) -> bool {
        let drawing = self.preview.as_ref().and_then(|p| p.drawing());
        drawing.is_some_and(|d| !matches!(d, Drawing::Failed(_)))
    }

    /// First visible line or row of the view that is shown.
    fn top_mut(&mut self, rendered: bool) -> &mut usize {
        if rendered && self.has_rendered() { &mut self.page.top } else { &mut self.top }
    }

    /// Moves the view that isn't shown to the place of the one that is.
    fn sync(&mut self, rendered: bool) {
        let Some(document) = self.preview.as_ref().and_then(|p| p.document()) else { return };
        if rendered {
            self.top = document.line_at(self.page.offset());
        } else {
            self.page.go_to(document.line_start(self.top));
        }
    }
}

impl ViewerState {
    /// Whether the rendered view is shown, if that is what the user prefers.
    pub fn is_rendered(&self, preferred: bool) -> bool {
        // Without a document after all, the file couldn't be read.
        let available = |r: &Rendering| !r.is_done() || r.document().is_some();
        preferred && !self.viewer.hex && self.rendering.as_ref().is_some_and(available)
    }

    /// The picture that is shown instead of text, if that is what the user prefers and the
    /// terminal can. It may still be on its way.
    pub fn drawing(&self, preferred: bool, images: &Images) -> Option<Drawing> {
        let wanted = preferred && !self.viewer.hex && images.supported();
        let drawing = self.drawing.as_ref().filter(|_| wanted)?.drawing();
        (!matches!(drawing, Drawing::Failed(_))).then_some(drawing)
    }
}

pub struct App {
    pub platform: Arc<dyn Platform>,
    pub files: Files,
    pub opening: Option<Opening>,
    /// Files from archives that applications may be showing.
    pub opened: Vec<Unpacked>,
    pub panels: [PanelView; 2],
    pub active: usize,
    pub command: TextInput,
    history: Vec<String>,
    history_pos: usize,
    previous_dir: Option<PathBuf>,
    pub dialog: Option<Dialog>,
    pub viewer: Option<ViewerState>,
    pub preview: Option<PreviewView>,
    /// Whether files that have a rendered view show it, rather than their source.
    pub rendered: bool,
    pub images: Images,
    /// Without one, the terminal's own colours.
    pub theme: Option<Theme>,
    /// Whether the terminal knows more than 256 colours.
    pub truecolour: bool,
    /// Whether the keyboard in use is this computer's, so that tfm can ask for the Shift key.
    pub watch_shift: bool,
    /// Whether the terminal's window or pane has the focus, as far as the terminal reports it.
    pub focused: bool,
    /// Whether Shift is held, so that the bottom line shows what the F-keys do with it.
    pub shift: bool,
    /// The configuration file.
    pub config: Option<PathBuf>,
    /// Whether to ask GitHub for new versions. Not before the settings are read.
    pub check_for_updates: bool,
    pub updates: Updates,
    pub remote: Remote,
    pub git: Git,
    /// The Git panel, if it is open. The preview has the same place, so only one of them is.
    pub git_view: Option<GitView>,
    pub quick_find: Option<String>,
    /// Places on the screen that act like a key when clicked; kept up to date by drawing.
    pub buttons: Vec<(Rect, KeyEvent)>,
    /// When and on what the last left click was, to recognize a double click.
    last_click: Option<(Instant, PathBuf)>,
    /// When and where a button was last clicked.
    last_press: Option<(Instant, Position)>,
    drag: Option<Drag>,
    pub jobs: Vec<RunningJob>,
    next_job: JobId,
    /// A short message above the command line, until the next key.
    pub notice: Option<String>,
    /// Size of the file list and of the viewer; kept up to date by drawing.
    pub page: usize,
    pub view_size: (usize, usize),
    last_check: Instant,
    check_interval: Duration,
}

impl App {
    pub fn new(platform: Arc<dyn Platform>, left: &Path, right: &Path) -> io::Result<App> {
        let files = Files::from(platform.clone());
        let view = |p: &Path| {
            let panel = Panel::new(files.clone(), p)?;
            Ok::<_, io::Error>(PanelView {
                panel,
                top: 0,
                list: Rect::default(),
                sort_label: Rect::default(),
            })
        };
        Ok(App {
            panels: [view(left)?, view(right)?],
            platform,
            files,
            opening: None,
            opened: Vec::new(),
            active: 0,
            command: TextInput::default(),
            history: Vec::new(),
            history_pos: 0,
            previous_dir: None,
            dialog: None,
            viewer: None,
            preview: None,
            rendered: true,
            images: Images::default(),
            theme: None,
            truecolour: true,
            watch_shift: false,
            focused: true,
            shift: false,
            config: None,
            check_for_updates: false,
            updates: Updates::default(),
            remote: Remote::default(),
            git: Git::default(),
            git_view: None,
            quick_find: None,
            last_click: None,
            last_press: None,
            drag: None,
            buttons: Vec::new(),
            jobs: Vec::new(),
            next_job: 1,
            notice: None,
            page: 20,
            view_size: (80, 24),
            last_check: Instant::now(),
            check_interval: MIN_CHECK_INTERVAL,
        })
    }

    /// Uses the settings in a configuration file, and saves changes there.
    pub fn configure(&mut self, path: Option<PathBuf>) {
        self.config = path;
        // A file with a mistake may say no as well.
        self.check_for_updates = false;
        let Some(path) = &self.config else { return };
        match config::load(path) {
            Ok(settings) => {
                self.check_for_updates = settings.check_for_updates;
                self.git.flat = !settings.git_tree;
                let name = settings.theme.filter(|n| !n.eq_ignore_ascii_case(theme::TERMINAL));
                let Some(name) = name else { return };
                self.theme = theme::find(&name).cloned();
                if self.theme.is_none() {
                    let name = display(name.as_ref());
                    self.notice = Some(format!("There is no theme \"{name}\". Shift+F9 to choose"));
                }
            }
            Err(e) => {
                let path = address::show(path);
                self.notice = Some(format!("Settings not used: {e} ({path})"));
            }
        }
    }

    pub fn panel(&self) -> &Panel {
        &self.panels[self.active].panel
    }

    fn panel_mut(&mut self) -> &mut Panel {
        &mut self.panels[self.active].panel
    }

    pub fn message(&mut self, title: &str, text: impl Into<String>) {
        self.dialog = Some(Dialog::Choice(Choice::message(title, text.into())));
    }

    pub fn error(&mut self, path: &Path, e: &io::Error) {
        let text = self.platform.explain_error(path, e);
        self.message("Error", format!("{}\n{text}", address::show(path)));
    }

    pub fn reload(&mut self) {
        for i in 0..2 {
            if address::is_remote(self.panels[i].panel.path()) {
                self.refresh_remote(i);
            }
        }
        self.reload_disk();
        self.git.refresh();
    }

    fn reload_disk(&mut self) {
        for i in 0..2 {
            let p = &mut self.panels[i].panel;
            let path = p.path().to_path_buf();
            if address::is_remote(&path) {
                continue;
            }
            if let Err(e) = p.reload() {
                self.notice = Some(self.platform.explain_error(&path, &e));
            }
        }
        self.close_unused_archives();
    }

    // --- Time passing ---

    /// Collects news from running jobs and rereads changed folders.
    pub fn tick(&mut self) {
        self.poll_jobs();
        self.poll_opening();
        self.poll_remote();
        self.poll_updates();
        if self.last_check.elapsed() > self.check_interval {
            let start = Instant::now();
            if self.panels.iter().any(|v| v.panel.is_stale()) {
                self.reload_disk();
            }
            // Huge or slow folders are checked less often, to take at most 5% of the time.
            self.check_interval = MIN_CHECK_INTERVAL.max(start.elapsed() * 20);
            self.last_check = Instant::now();
        }
        self.update_preview();
        self.poll_git();
    }

    /// Whether holding Shift would change what the screen shows.
    pub fn watches_shift(&self) -> bool {
        self.watch_shift && self.focused && self.dialog.is_none() && self.viewer.is_none()
    }

    /// Returns whether Shift was pressed or released since the last time.
    pub fn update_shift(&mut self) -> bool {
        let held = self.watches_shift() && self.platform.shift_held();
        std::mem::replace(&mut self.shift, held) != held
    }

    /// How long to wait for a key before looking for news again.
    pub fn refresh_interval(&self) -> Duration {
        let working = |v: &ViewerState| {
            v.viewer.is_highlighting() || v.rendering.as_ref().is_some_and(|r| !r.is_done())
        };
        if self.viewer.as_ref().is_some_and(working) {
            return Duration::from_millis(50);
        }
        if let Some(drawing) =
            self.viewer.as_ref().and_then(|v| v.drawing(self.rendered, &self.images))
            && self.dialog.is_none()
        {
            let shown = drawing.picture().is_some_and(|p| self.images.is_ready(p));
            return Duration::from_millis(if shown { 500 } else { 20 });
        }
        let preview = self.preview.as_ref().and_then(|v| v.preview.as_ref());
        Duration::from_millis(match preview {
            Some(p) if !p.is_done() => 50,
            Some(_) if self.images.is_waiting() => 20,
            _ if self.opening.is_some() || self.remote.is_busy() || self.git.is_busy() => 50,
            _ if matches!(self.dialog, Some(Dialog::CheckingUpdates)) => 50,
            _ if !self.jobs.is_empty() => 100,
            _ => 500,
        })
    }

    /// Decides on the picture for the next drawing. Returns whether the screen has to be cleared,
    /// to remove the one that is there.
    pub fn update_images(&mut self) -> bool {
        // Text drawn over a picture would be covered by it, or cut a hole into it.
        let wanted = if self.dialog.is_some() {
            None
        } else if let Some(viewer) = &self.viewer {
            let drawing = viewer.drawing(self.rendered, &self.images);
            drawing.and_then(|d| Some((d.picture()?.clone(), viewer.room)))
        } else {
            self.preview.as_ref().and_then(|v| {
                let picture = v.preview.as_ref()?.with(|content, _| match content {
                    Content::Image { picture, .. } => picture.clone(),
                    Content::Text { drawing, .. } if self.rendered => {
                        drawing.as_ref()?.picture().cloned()
                    }
                    _ => None,
                })?;
                Some((picture, v.room))
            })
        };
        self.images.update(wanted.filter(|(_, room)| room.width > 0 && room.height > 0))
    }

    /// Makes the preview follow the cursor, and changes to the file.
    fn update_preview(&mut self) {
        let Some(view) = &mut self.preview else { return };
        let panel = &self.panels[self.active].panel;
        // On ".." it shows the panel's own folder.
        let (path, stamp) = match (panel.current(), panel.current_path()) {
            (Some(e), Some(path)) => (path, (e.size, e.modified)),
            _ => (panel.path().to_path_buf(), (0, None)),
        };
        let old = view.preview.take().filter(|p| p.path == path);
        view.preview = match old {
            Some(p) if p.stamp == stamp => Some(p),
            old => {
                if old.is_none() {
                    view.top = 0;
                    view.page = Page::default();
                }
                let pictures = self.images.supported();
                Some(Preview::start(self.files.clone(), path, stamp, old.as_ref(), pictures))
            }
        };
    }

    fn poll_jobs(&mut self) {
        let mut finished = Vec::new();
        for (i, r) in self.jobs.iter_mut().enumerate() {
            if r.question.is_some() {
                continue;
            }
            match r.job.poll() {
                // A question that crossed with the cancellation needs no answer.
                Some(ops::Event::Question(q)) if !r.cancelling => r.question = Some(q),
                Some(ops::Event::Finished(s)) => finished.push((i, s)),
                _ => {}
            }
        }
        for (i, summary) in finished.into_iter().rev() {
            let r = self.jobs.remove(i);
            self.job_finished(r, &summary);
        }
        // Only a dialog the user is already looking at may turn into a question.
        if let Some(Dialog::Progress(id, _)) = self.dialog {
            self.show_job(id);
        }
    }

    fn job_finished(&mut self, r: RunningJob, s: &Summary) {
        if matches!(self.dialog, Some(Dialog::Progress(id, _)) if id == r.id) {
            self.dialog = None;
        }
        if let Some(unpacked) = r.unpacked {
            if !s.cancelled && s.skipped == 0 {
                self.unpacked(unpacked);
            }
            return;
        }
        if !s.cancelled && s.skipped == 0 {
            for v in &mut self.panels {
                v.panel.deselect(&r.job.sources);
            }
        }
        self.reload();
        if let (OpKind::MakeDir, [path]) = (r.job.kind, &r.job.sources[..]) {
            self.move_to_new(path);
            self.remote.created = Some(path.clone()).filter(|p| address::is_remote(p));
        }
        let what = match r.job.kind {
            OpKind::Copy => "Copy",
            OpKind::Move => "Move",
            OpKind::Trash => commands::MOVE_TO_TRASH,
            OpKind::Delete => "Delete",
            OpKind::MakeDir => "Make folder",
            OpKind::Link { .. } => "Create link",
        };
        self.notice = Some(match s {
            Summary { cancelled: true, .. } => format!("{what}: cancelled"),
            Summary { nothing_packed: true, .. } => {
                format!("{what}: everything was skipped, so no ZIP file was created")
            }
            Summary { skipped: 0, .. } => format!("{what}: done"),
            Summary { skipped, .. } => format!("{what}: done, {skipped} skipped"),
        });
    }

    pub fn job(&self, id: JobId) -> Option<&RunningJob> {
        self.jobs.iter().find(|r| r.id == id)
    }

    pub fn start_job(&mut self, request: Request, unpacked: Option<Unpacked>) {
        let id = self.next_job;
        self.next_job += 1;
        let job = Job::start(self.files.clone(), request);
        self.jobs.push(RunningJob { id, job, question: None, cancelling: false, unpacked });
        self.follow(id);
    }

    /// Shows a job's dialog, unless it ends within a moment.
    fn follow(&mut self, id: JobId) {
        self.dialog = None;
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(150) {
            self.poll_jobs();
            match self.job(id) {
                None => return,
                Some(r) if r.question.is_some() => break,
                Some(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        self.show_job(id);
    }

    pub fn show_job(&mut self, id: JobId) {
        let Some(r) = self.job(id) else {
            self.dialog = None;
            return;
        };
        let Some(q) = &r.question else {
            let focus = match self.dialog {
                Some(Dialog::Progress(_, focus)) => focus,
                _ => ProgressFocus::default(),
            };
            self.dialog = Some(Dialog::Progress(id, focus));
            return;
        };
        if let (Some(unpacked), Question::Error { message, disconnected: None, .. }) =
            (&r.unpacked, q)
        {
            // Without the file there is nothing to show, so there is nothing to decide either.
            let text = format!("{}\n{message}", address::show(&unpacked.path));
            self.cancel_job(id);
            return self.message("Error", text);
        }
        let answer = |a| Reply::Answer(id, a);
        let describe = |i: &ops::FileInfo| {
            let size = if i.is_dir { "folder".into() } else { crate::format::size(i.size) };
            let time = i.modified.map(crate::format::full_time).unwrap_or_default();
            format!("{size}, {time}")
        };
        let choice = match q {
            Question::Conflict {
                source,
                source_info,
                destination,
                destination_info,
                can_overwrite,
            } => {
                let mut buttons = Vec::new();
                if *can_overwrite {
                    buttons.push(button(
                        "Overwrite",
                        'o',
                        answer(Answer::Overwrite { all: false }),
                    ));
                    buttons.push(button("All", 'a', answer(Answer::Overwrite { all: true })));
                }
                buttons.push(button("Skip", 's', answer(Answer::Skip { all: false })));
                buttons.push(button("Skip all", 'k', answer(Answer::Skip { all: true })));
                buttons.push(button("Rename", 'r', Reply::AskName(id)));
                buttons.push(button("Cancel", 'c', answer(Answer::Cancel)));
                Choice {
                    title: "Already exists".into(),
                    lines: vec![
                        address::show(destination),
                        String::new(),
                        format!("Existing: {}", describe(destination_info)),
                        format!("New:      {}", describe(source_info)),
                        format!("From:     {}", address::show(source)),
                    ],
                    buttons,
                    focus: 0,
                    vertical: false,
                    danger: false,
                }
            }
            Question::ArchiveExists { path, info, can_overwrite, can_add } => {
                let mut buttons = vec![
                    button("Rename", 'r', Reply::AskName(id)),
                    button("Cancel", 'c', answer(Answer::Cancel)),
                ];
                if *can_add {
                    buttons.insert(0, button("Add to it", 'a', answer(Answer::Add)));
                }
                if *can_overwrite {
                    let overwrite = answer(Answer::Overwrite { all: false });
                    buttons.insert(0, button("Overwrite", 'o', overwrite));
                }
                Choice {
                    title: "Already exists".into(),
                    lines: vec![
                        address::show(path),
                        String::new(),
                        format!("Existing: {}", describe(info)),
                        "Overwriting it replaces the whole ZIP file.".into(),
                    ],
                    buttons,
                    focus: 0,
                    vertical: false,
                    danger: false,
                }
            }
            Question::Password { path, wrong } => {
                let label = password_label(path, *wrong);
                return self.ask("Password", label, "", Purpose::JobPassword(id));
            }
            Question::Error { path, message, choices, disconnected } => Choice {
                title: "Error".into(),
                lines: vec![address::show(path), String::new(), message.clone()],
                buttons: match choices {
                    _ if let Some(server) = disconnected => {
                        let mut buttons = vec![
                            button("Reconnect", 'r', Reply::Reconnect(id, server.clone())),
                            button("Skip", 's', answer(Answer::Skip { all: false })),
                            button("Skip all", 'k', answer(Answer::Skip { all: true })),
                            button("Cancel", 'c', answer(Answer::Cancel)),
                        ];
                        if r.unpacked.is_some() {
                            // Only one file, so there is nothing to go on with.
                            buttons.drain(1..3);
                        }
                        buttons
                    }
                    Choices::RetryOrSkip => vec![
                        button("Retry", 'r', answer(Answer::Retry)),
                        button("Skip", 's', answer(Answer::Skip { all: false })),
                        button("Skip all", 'k', answer(Answer::Skip { all: true })),
                        button("Cancel", 'c', answer(Answer::Cancel)),
                    ],
                    Choices::Retry => vec![
                        button("Retry", 'r', answer(Answer::Retry)),
                        button("Cancel", 'c', answer(Answer::Cancel)),
                    ],
                    Choices::Stop => vec![button("OK", 'o', answer(Answer::Cancel))],
                },
                focus: 0,
                vertical: false,
                danger: true,
            },
        };
        self.dialog = Some(Dialog::Choice(choice));
    }

    pub fn answer(&mut self, id: JobId, answer: Answer) {
        if let Some(r) = self.jobs.iter_mut().find(|r| r.id == id) {
            r.question = None;
            if answer == Answer::Cancel {
                r.cancelling = true;
                r.job.cancel();
            } else {
                r.job.answer(answer);
            }
        }
        self.follow(id);
    }

    /// Ends all operations before tfm quits.
    /// They get this long to remove unfinished copies, because a server may never answer.
    pub fn finish(&mut self, patience: Duration) {
        self.jobs.iter_mut().for_each(|r| r.job.cancel());
        let start = Instant::now();
        while start.elapsed() < patience && !self.jobs.iter().all(|r| r.job.is_finished()) {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.files.remotes().disconnect_all();
        self.jobs.clear();
    }

    fn cancel_job(&mut self, id: JobId) {
        if let Some(r) = self.jobs.iter_mut().find(|r| r.id == id) {
            r.question = None;
            r.cancelling = true;
            r.job.cancel();
        }
    }

    // --- Keys ---

    pub fn paste(&mut self, text: &str) {
        if self.dialog.is_none() && self.viewer.is_none() && self.types_message() {
            return self.git.message().insert(text);
        }
        match &mut self.dialog {
            Some(Dialog::Input(d)) if d.focus == InputFocus::Field => d.input.insert(text),
            Some(Dialog::Palette(p)) => p.insert(text),
            Some(Dialog::Link(d)) if d.focus == LinkFocus::Place => d.place.insert(text),
            Some(Dialog::Secret(d)) if d.focus == InputFocus::Field => d.input.insert(text),
            Some(Dialog::ServerForm(d)) => {
                if let Some(input) = d.input() {
                    input.insert(text);
                }
            }
            Some(Dialog::Transfer(d)) => {
                if let Some(input) = d.input() {
                    input.insert(text);
                }
            }
            None if self.viewer.is_none() => self.command.insert(text),
            _ => {}
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Effect> {
        self.notice = None;
        self.drag = None;
        if self.dialog.is_some() {
            return self.dialog_key(key);
        }
        if self.viewer.is_some() {
            self.viewer_key(key);
            return None;
        }
        if self.quick_find.is_some() && self.quick_find_key(key) {
            return None;
        }
        self.panel_key(key)
    }

    pub fn mouse(&mut self, mouse: MouseEvent) -> Option<Effect> {
        match mouse.kind {
            MouseEventKind::ScrollUp => self.wheel(KeyCode::Up, mouse),
            MouseEventKind::ScrollDown => self.wheel(KeyCode::Down, mouse),
            MouseEventKind::Drag(MouseButton::Right) => self.drag_to(mouse.row),
            MouseEventKind::Up(_) => self.drag = None,
            MouseEventKind::Down(button) => {
                self.drag = None;
                let at = Position::new(mouse.column, mouse.row);
                let hit = self.buttons.iter().find(|(area, _)| area.contains(at));
                if let (MouseButton::Left, Some(&(_, key))) = (button, hit) {
                    self.last_click = None;
                    // The second half of a double click must not answer the question that
                    // appeared after the first half.
                    let again = self.last_press.is_some_and(|(time, p)| {
                        time.elapsed() < DOUBLE_CLICK
                            && p.x.abs_diff(at.x) <= 1
                            && p.y.abs_diff(at.y) <= 1
                    });
                    let answers = match self.dialog {
                        Some(Dialog::Choice(_) | Dialog::Places(_) | Dialog::Palette(_)) => true,
                        // The arrows can be clicked quickly.
                        Some(Dialog::Settings(_)) => !matches!(key.code, KeyCode::Char('<' | '>')),
                        _ => false,
                    };
                    if again && answers {
                        return None;
                    }
                    self.last_press = Some((Instant::now(), at));
                    return self.key(key);
                }
                if self.dialog.is_none() && self.viewer.is_none() {
                    return self.click(button, at);
                }
            }
            _ => {}
        }
        None
    }

    /// The wheel scrolls like the arrow keys, but never moves between a dialog's buttons.
    fn wheel(&mut self, arrow: KeyCode, mouse: MouseEvent) {
        if let Some(view) = &mut self.preview
            && self.dialog.is_none()
            && self.viewer.is_none()
        {
            view.focused = view.area.contains(Position::new(mouse.column, mouse.row));
        }
        if let Some(view) = &mut self.git_view
            && self.dialog.is_none()
            && self.viewer.is_none()
        {
            view.focused = view.area.contains(Position::new(mouse.column, mouse.row));
        }
        if matches!(self.dialog, None | Some(Dialog::Palette(_))) {
            self.key(arrow.into());
        }
    }

    fn click(&mut self, button: MouseButton, at: Position) -> Option<Effect> {
        self.notice = None;
        self.quick_find = None;
        let last = self.last_click.take();
        if let Some(view) = &mut self.preview {
            view.focused = view.area.contains(at);
        }
        if let Some(view) = &mut self.git_view {
            view.focused = view.area.contains(at);
            if view.focused {
                self.git.engaged = true;
                return self.git_click(button, at);
            }
        }
        let on_sort = self.panels.iter().position(|v| v.sort_label.contains(at));
        if let (MouseButton::Left, Some(i)) = (button, on_sort) {
            self.active = i;
            // So that a double click can't also choose from the menu.
            self.last_press = Some((Instant::now(), at));
            self.sort_menu();
            return None;
        }
        let i = self.panels.iter().position(|v| v.list.contains(at))?;
        self.active = i;
        let view = &mut self.panels[i];
        let row = view.top + usize::from(at.y - view.list.y);
        // Below the last entry a click only activates the panel.
        let name = view.panel.entries().nth(row)?.name.clone();
        view.panel.move_to(row);
        match button {
            MouseButton::Left => {
                // Compared by path, because the entry at this position may have changed.
                let path = view.panel.path().join(&name);
                if last.is_some_and(|(time, p)| p == path && time.elapsed() < DOUBLE_CLICK) {
                    return self.open_current();
                }
                self.last_click = Some((Instant::now(), path));
            }
            MouseButton::Right => {
                let select = !view.panel.current().is_some_and(|e| view.panel.is_selected(e));
                view.panel.set_selected(row..=row, select);
                self.drag = Some(Drag { panel: i, select, last: name });
            }
            MouseButton::Middle => {}
        }
        None
    }

    fn drag_to(&mut self, y: u16) {
        let Some(drag) = &mut self.drag else { return };
        let view = &mut self.panels[drag.panel];
        // Past the top or bottom edge, every movement goes one entry further and so scrolls.
        let row = if y < view.list.y {
            view.top.saturating_sub(1)
        } else {
            view.top + usize::from((y - view.list.y).min(view.list.height))
        };
        view.panel.move_to(row);
        let row = view.panel.cursor();
        // A fast mouse skips rows, so take everything since the last one.
        let last = view.panel.entries().position(|e| e.name == drag.last).unwrap_or(row);
        view.panel.set_selected(row.min(last)..=row.max(last), drag.select);
        if let Some(e) = view.panel.current() {
            drag.last = e.name.clone();
        }
    }

    fn panel_key(&mut self, key: KeyEvent) -> Option<Effect> {
        let page = self.page.max(2) - 1;
        let rendered = self.rendered;
        if self.git_focused() {
            return self.git_key(key);
        }
        if let Some(view) = &mut self.git_view
            && key.code == KeyCode::Tab
            && key.modifiers.is_empty()
        {
            view.focused = true;
            self.git.engaged = true;
            return None;
        }
        if let Some(view) = &mut self.preview
            && key.modifiers.is_empty()
        {
            match key.code {
                KeyCode::Tab => view.focused = !view.focused,
                code if view.focused => {
                    let top = view.top_mut(rendered);
                    match code {
                        KeyCode::Up => *top = top.saturating_sub(1),
                        KeyCode::Down => *top += 1,
                        KeyCode::PageUp => *top = top.saturating_sub(page),
                        KeyCode::PageDown => *top += page,
                        KeyCode::Home => *top = 0,
                        KeyCode::End => *top = usize::MAX / 2,
                        _ => return self.other_panel_key(key),
                    }
                }
                _ => return self.other_panel_key(key),
            }
            return None;
        }
        self.other_panel_key(key)
    }

    fn other_panel_key(&mut self, key: KeyEvent) -> Option<Effect> {
        if let Some(action) = commands::find(key) {
            return self.act(action);
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let page = self.page.max(2) as isize - 1;
        match key.code {
            KeyCode::Char(c) if alt && !ctrl => {
                self.quick_find = Some(String::new());
                self.quick_find_type(c);
            }
            // A shortcut without a command must not type or select anything.
            KeyCode::Char(_) if ctrl && !alt => {}
            KeyCode::PageDown if ctrl => return self.enter_dir_only(),
            KeyCode::Tab => self.active = 1 - self.active,
            KeyCode::Enter => return self.enter(),
            KeyCode::Up if shift => {
                self.panel_mut().toggle_current();
                self.panel_mut().move_by(-1);
            }
            KeyCode::Down if shift => self.select_down(),
            KeyCode::Up => self.panel_mut().move_by(-1),
            KeyCode::Down => self.panel_mut().move_by(1),
            KeyCode::PageUp => self.panel_mut().move_by(-page),
            KeyCode::PageDown => self.panel_mut().move_by(page),
            // With text on the command line these edit it; otherwise they act on the panel.
            KeyCode::Char(' ') if self.command.is_empty() => self.select_down(),
            KeyCode::Left if self.command.is_empty() => self.panel_mut().move_by(-page),
            KeyCode::Right if self.command.is_empty() => self.panel_mut().move_by(page),
            KeyCode::Home if self.command.is_empty() => self.panel_mut().move_to(0),
            KeyCode::End if self.command.is_empty() => self.panel_mut().move_to(usize::MAX),
            _ => {
                self.command.key(key);
            }
        }
        None
    }

    /// Switches between source and rendered view, for the preview and the viewer.
    fn toggle_rendered(&mut self) {
        let (width, height) = self.view_size;
        let rendered = self.rendered;
        if let Some(state) = &mut self.viewer {
            if let Some(drawing) = &state.drawing {
                state.notice = match drawing.drawing() {
                    _ if !self.images.supported() => Some(NO_IMAGES.into()),
                    Drawing::Failed(why) => Some(format!("Can't show it: {why}")),
                    _ => None,
                };
                if state.notice.is_some() {
                    return;
                }
                let hex = state.viewer.hex;
                if hex {
                    state.viewer.toggle_hex();
                }
                return self.set_rendered(hex || !rendered);
            }
            if state.rendering.is_none() {
                state.notice = Some(no_rendering(&state.path, state.viewer.size()));
                return;
            }
            if state.is_rendered(rendered) {
                state.viewer.go_to(state.page.offset(), width, height);
            } else {
                state.page.go_to(state.viewer.top());
            }
            state.viewer.found = None;
            if state.viewer.hex {
                // Leave the bytes for the rendered view, whatever was shown before them.
                state.viewer.toggle_hex();
                self.set_rendered(true);
                return;
            }
        } else if !self.preview.as_ref().is_some_and(|v| v.has_rendered() || v.has_drawing()) {
            let preview = self.preview.as_ref().map(|v| v.preview.as_ref());
            self.notice = Some(match preview {
                Some(Some(p)) if svg::is_svg(&p.path) => match p.drawing() {
                    Some(Drawing::Failed(why)) => format!("Can't show it: {why}"),
                    _ => NO_IMAGES.into(),
                },
                Some(_) => NO_RENDERED_VIEW.into(),
                None => "Open the preview (Ctrl+Q) or the viewer (F3) first".into(),
            });
            return;
        }
        self.set_rendered(!rendered);
    }

    fn set_rendered(&mut self, rendered: bool) {
        if rendered != self.rendered {
            if let Some(view) = &mut self.preview {
                view.sync(self.rendered);
            }
            self.rendered = rendered;
        }
    }

    fn select_down(&mut self) {
        self.panel_mut().toggle_current();
        self.panel_mut().move_by(1);
    }

    fn insert_quoted(&mut self, text: Option<String>) {
        if let Some(text) = text {
            let quoted = self.platform.quote(&text);
            self.command.insert(&format!("{quoted} "));
        }
    }

    fn browse_history(&mut self, delta: isize) {
        self.history_pos = self.history_pos.saturating_add_signed(delta).min(self.history.len());
        let text = self.history.get(self.history_pos).cloned().unwrap_or_default();
        self.command.set(text);
    }

    /// Opens the job that needs an answer, or else the oldest one.
    fn next_job_dialog(&mut self) {
        let waiting = self.jobs.iter().find(|r| r.question.is_some());
        match waiting.or(self.jobs.first()).map(|r| r.id) {
            Some(id) => self.show_job(id),
            None => self.notice = Some("No background operations".into()),
        }
    }

    // --- Quick find ---

    fn quick_find_type(&mut self, c: char) {
        let mut typed = self.quick_find.clone().unwrap_or_default();
        typed.push(c);
        let from = self.panel().cursor();
        // As in FAR, a character that matches nothing isn't accepted.
        if self.panel_mut().find(&typed, from, false) {
            self.quick_find = Some(typed);
        }
    }

    /// Returns false if the key ends quick find and should be handled as usual.
    fn quick_find_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let typed = self.quick_find.clone().unwrap_or_default();
        let cursor = self.panel().cursor();
        match key.code {
            KeyCode::Char('s') if ctrl => {
                self.panel_mut().find(&typed, cursor + 1, false);
            }
            KeyCode::Char('p') if ctrl => {
                let from = cursor + self.panel().len() - 1;
                self.panel_mut().find(&typed, from, true);
            }
            KeyCode::Char(c) if !ctrl => self.quick_find_type(c),
            KeyCode::Backspace => {
                let mut typed = typed;
                typed.pop();
                self.quick_find = Some(typed);
            }
            KeyCode::Esc => self.quick_find = None,
            _ => {
                self.quick_find = None;
                return false;
            }
        }
        true
    }

    // --- Opening things ---

    pub fn open_dir(&mut self, path: &Path) {
        if address::is_remote(path) {
            return self.open_remote(path);
        }
        match self.files.archive_of(path) {
            Some((archive, _)) if !self.files.is_ready(&archive) => {
                self.enter_archive(path.to_path_buf(), archive, None);
            }
            _ => self.show_dir(path),
        }
    }

    pub fn show_dir(&mut self, path: &Path) {
        match self.files.list(path) {
            Ok(listing) => self.show_listing(path, listing),
            Err(e) => {
                self.error(path, &e);
                self.close_unused_archives();
            }
        }
    }

    /// Goes to a folder that has been read already.
    pub fn show_listing(&mut self, path: &Path, listing: Listing) {
        let old = self.panel().path().to_path_buf();
        self.panel_mut().show(path, listing);
        if old != path {
            self.previous_dir = Some(old);
        }
        self.close_unused_archives();
    }

    fn go_up(&mut self) {
        if address::is_top(self.panel().path()) {
            return;
        }
        if let Some(parent) = self.panel().path().parent().map(Path::to_path_buf) {
            self.open_dir(&parent);
        }
    }

    fn enter_dir_only(&mut self) -> Option<Effect> {
        if self.panel().current().is_some_and(|e| e.is_dir()) { self.open_current() } else { None }
    }

    fn enter(&mut self) -> Option<Effect> {
        if self.command.text().trim().is_empty() {
            self.command.set("");
            self.open_current()
        } else {
            self.run_command_line()
        }
    }

    fn open_current(&mut self) -> Option<Effect> {
        let kind = self.panel().current()?.kind;
        if kind == Kind::Parent {
            self.go_up();
            return None;
        }
        let path = self.panel().current_path()?;
        match kind {
            Kind::Dir | Kind::LinkToDir => self.open_dir(&path),
            Kind::File | Kind::LinkToFile if self.in_archive() || self.in_remote() => {
                // Some servers call every file executable. Then its content tells, once it is here.
                let files = || self.panel().entries().filter(|e| e.kind == Kind::File);
                let marked = self.panel().current().is_some_and(|e| e.executable)
                    && files().any(|e| !e.executable);
                // On Windows, the name says it.
                if marked || (cfg!(windows) && self.platform.is_program(&path)) {
                    self.refuse_program(&path);
                } else {
                    self.unpack(path, false);
                }
            }
            Kind::File | Kind::LinkToFile if is_zip_name(&path) => self.open_dir(&path),
            Kind::File | Kind::LinkToFile if self.platform.is_program(&path) => {
                let mut command = Command::new(&path);
                command.current_dir(self.panel().path());
                if self.platform.is_windowed(&path) {
                    self.start_windowed(&path, command);
                    return None;
                }
                return Some(Effect::Run { title: address::show(&path), command });
            }
            Kind::File | Kind::LinkToFile => self.open_in_application(&path),
            Kind::BrokenLink => self.message("Error", "The link's target doesn't exist."),
            Kind::Special | Kind::Parent => {}
        }
        None
    }

    /// Says why a program in an archive or on a server doesn't run.
    pub fn refuse_program(&mut self, path: &Path) {
        let text = if address::is_remote(path) {
            "Copy this program to this computer first (F5) to run it"
        } else {
            "Copy this program out first (F5) to run it"
        };
        self.notice = Some(text.into());
    }

    fn start_windowed(&mut self, path: &Path, mut command: Command) {
        // Only the system's own way of opening asks for an administrator's permission.
        const ELEVATION_REQUIRED: i32 = 740;
        match self.platform.start(&mut command) {
            Ok(()) => self.notice = Some(format!("Started {}", address::show(path))),
            Err(e) if cfg!(windows) && e.raw_os_error() == Some(ELEVATION_REQUIRED) => {
                self.open_in_application(path);
            }
            Err(e) => self.error(path, &e),
        }
    }

    pub fn open_in_application(&mut self, path: &Path) {
        match self.platform.open_command(path).output() {
            Ok(out) if out.status.success() => {}
            // Explorer reports failure even when it worked.
            Ok(_) if cfg!(windows) => {}
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stderr).trim().to_string();
                self.message("Can't open", text);
            }
            Err(e) => self.error(path, &e),
        }
    }

    /// On "..", shows the panel's own folder.
    fn show_properties(&mut self) {
        if self.refuse_in_archive("The system can't show properties of files inside a ZIP file")
            || self.refuse_in_remote("The system can't show properties of files on a server")
        {
            return;
        }
        let current = self.panel().current_path();
        let path = current.unwrap_or_else(|| self.panel().path().to_path_buf());
        match self.platform.show_properties(&path) {
            // The window isn't visible in a remote session, so say where it is.
            Ok(()) if cfg!(windows) => {
                self.notice = Some("Windows shows the properties on this PC's screen".into());
            }
            Ok(()) => self.notice = Some("Finder shows the properties on the Mac's screen".into()),
            Err(e) => self.error(&path, &e),
        }
    }

    pub fn run_command_line(&mut self) -> Option<Effect> {
        let line = self.command.text().trim().to_string();
        let own = line == "exit" || parse_cd(&line).is_some();
        // The command stays, to run it elsewhere.
        if !own
            && (self.refuse_in_archive("Commands can't run inside a ZIP file, except cd")
                || self.refuse_in_remote("Commands can't run on a server, except cd"))
        {
            return None;
        }
        self.command.set("");
        if line == "exit" {
            return self.act(Action::Quit);
        }
        if self.history.last() != Some(&line) {
            self.history.push(line.clone());
        }
        self.history_pos = self.history.len();
        if let Some(target) = parse_cd(&line) {
            let path = match target.as_str() {
                "-" => self.previous_dir.clone()?,
                t => self.resolve(t),
            };
            self.open_dir(&path);
            return None;
        }
        let mut command = self.platform.shell_command(&line);
        let folder = self.panel().path().to_path_buf();
        command.current_dir(&folder);
        if self.platform.starts_windowed(&line, &folder) {
            match self.platform.start(&mut command) {
                Ok(()) => self.notice = Some(format!("Started {line}")),
                Err(e) => self.error(&folder, &e),
            }
            return None;
        }
        Some(Effect::Run { title: line, command })
    }

    // --- Actions ---

    pub fn act(&mut self, action: Action) -> Option<Effect> {
        if self.git_focused()
            && let Some(done) = self.git_action(action)
        {
            return done;
        }
        match action {
            Action::Palette => self.dialog = Some(Dialog::Palette(Palette::default())),
            Action::View => self.view(),
            Action::Edit => return self.edit(),
            Action::Copy => self.ask_transfer(OpKind::Copy),
            Action::Move => self.ask_transfer(OpKind::Move),
            Action::Rename => {
                if let Some(path) = self.panel().current_path() {
                    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    self.ask("Rename", "New name:".into(), &name, Purpose::Rename(path));
                }
            }
            Action::Link => self.ask_link(),
            Action::MakeDir => self.ask("Make folder", "Name:".into(), "", Purpose::MakeDir),
            Action::Trash => self.confirm_delete(OpKind::Trash),
            Action::Delete => self.confirm_delete(OpKind::Delete),
            Action::SortMenu => self.sort_menu(),
            Action::Settings => self.open_settings(),
            Action::Update => self.check_for_update_now(),
            Action::Places(panel) => self.open_places(panel.unwrap_or(self.active), None),
            Action::Disconnect => self.disconnect(),
            Action::Servers => self.open_servers(self.active, false, None),
            Action::Sort(key) => self.panel_mut().sort_by(key),
            Action::Mask => {
                let purpose = Purpose::Mask { mode: MaskMode::Select, folders: false };
                self.ask("Select", "Mask, e.g. *.jpg,*.png|draft*:".into(), "*", purpose);
            }
            Action::Properties => self.show_properties(),
            Action::Hidden => {
                let show = !self.panel().show_hidden();
                self.panel_mut().set_show_hidden(show);
            }
            Action::Select => self.select_down(),
            Action::Git => self.toggle_git_panel(),
            Action::GitLayout => self.switch_git_layout(),
            Action::GitRefresh => self.refresh_git(),
            Action::Preview => {
                self.git_view = None;
                self.preview = if self.preview.is_some() { None } else { Some(Default::default()) }
            }
            Action::Rendered => self.toggle_rendered(),
            Action::SwapPanels => self.panels.swap(0, 1),
            Action::QuickFind => self.quick_find = Some(String::new()),
            Action::ParentFolder => self.go_up(),
            Action::RootFolder => {
                let path = self.panel().path();
                let top = path.ancestors().find(|p| address::is_top(p));
                if let Some(root) = top.or(path.ancestors().last()).map(Path::to_path_buf) {
                    self.open_dir(&root);
                }
            }
            Action::Jobs => self.next_job_dialog(),
            Action::Output => return Some(Effect::ShowOutput),
            Action::EarlierCommand => self.browse_history(-1),
            Action::LaterCommand => self.browse_history(1),
            Action::InsertName => {
                let name = self.panel().current().map(|e| e.name.to_string_lossy().into_owned());
                self.insert_quoted(name);
            }
            Action::InsertPath => {
                let path = self.panel().current_path().map(|p| address::text(&p));
                self.insert_quoted(path);
            }
            Action::ClearCommandLine => self.command.set(""),
            Action::Quit => {
                if self.jobs.is_empty() {
                    return Some(Effect::Quit);
                }
                self.dialog = Some(Dialog::Choice(Choice {
                    title: "Quit".into(),
                    lines: vec!["Operations are still running. Cancel them and quit?".into()],
                    buttons: vec![
                        button("Keep running", 'k', Reply::Close),
                        button("Cancel them and quit", 'q', Reply::Quit),
                    ],
                    focus: 0,
                    vertical: false,
                    danger: true,
                }));
            }
        }
        None
    }

    pub fn ask(&mut self, title: &str, label: String, text: &str, purpose: Purpose) {
        let input = TextInput::prefilled(text);
        let (title, focus) = (title.into(), InputFocus::Field);
        self.dialog = Some(Dialog::Input(InputDialog { title, label, input, purpose, focus }));
    }

    fn current_file(&mut self) -> Option<PathBuf> {
        match self.panel().current()?.kind {
            Kind::File | Kind::LinkToFile => self.panel().current_path(),
            _ => {
                self.notice = Some("This works on files only".into());
                None
            }
        }
    }

    fn view(&mut self) {
        let Some(path) = self.current_file() else { return };
        if self.in_archive() || self.in_remote() {
            self.unpack(path, true);
        } else {
            self.view_file(&path, path.clone(), None);
        }
    }

    /// Shows a file, under the name `path` if it is a copy of that one.
    pub fn view_file(&mut self, file: &Path, path: PathBuf, unpacked: Option<Unpacked>) {
        match Viewer::open(file) {
            Ok(viewer) => {
                let small = viewer.size() <= render::MAX_BYTES;
                let renderer = render::renderer(&path).filter(|_| !viewer.hex);
                let rendering =
                    renderer.filter(|_| small).map(|r| Rendering::start(file.to_path_buf(), r));
                let drawn = svg::is_svg(&path) && !viewer.hex;
                let drawing = (drawn && small).then(|| svg::Rendering::start(file.to_path_buf()));
                let refused = (renderer.is_some() || drawn) && !small && self.rendered;
                let notice = refused.then(|| no_rendering(&path, viewer.size()));
                // Usually it takes no time, so don't draw an empty screen before.
                let start = Instant::now();
                let waits = || {
                    rendering.as_ref().is_some_and(|r| r.document().is_none() && !r.is_done())
                        || drawing.as_ref().is_some_and(|d| !d.is_done())
                };
                while waits() && start.elapsed() < Duration::from_millis(50) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                self.viewer = Some(ViewerState {
                    viewer,
                    rendering,
                    drawing,
                    room: Size::default(),
                    page: Page::default(),
                    path,
                    last_search: String::new(),
                    has_match: false,
                    notice,
                    _unpacked: unpacked,
                });
            }
            Err(e) => self.error(&path, &e),
        }
    }

    fn edit(&mut self) -> Option<Effect> {
        if self.refuse_in_archive("Copy the file out of the ZIP file first (F5) to edit it")
            || self.refuse_in_remote("Copy the file to this computer first (F5) to edit it")
        {
            return None;
        }
        let path = self.current_file()?;
        let mut command = self.platform.editor_command(&path);
        command.current_dir(self.panel().path());
        Some(Effect::Edit(command))
    }

    fn ask_transfer(&mut self, kind: OpKind) {
        let sources = self.panel().targets();
        if sources.is_empty() {
            return;
        }
        let verb = if kind == OpKind::Copy { "Copy" } else { "Move" };
        let target = self.other_folder();
        let label = format!("{verb} {} to:", describe(&sources));
        let dialog = TransferDialog::new(kind, sources, label, &target);
        self.dialog = Some(Dialog::Transfer(dialog));
    }

    /// The other panel's folder as text to edit, with a separator at the end.
    fn other_folder(&self) -> String {
        let folder = self.panels[1 - self.active].panel.path();
        let separator = if address::is_remote(folder) { '/' } else { MAIN_SEPARATOR };
        let mut text = address::text(folder);
        if !text.ends_with(separator) {
            text.push(separator);
        }
        text
    }

    fn ask_link(&mut self) {
        let sources = self.panel().targets();
        let Some(first) = sources.first() else { return };
        let folder = self.panels[1 - self.active].panel.path();
        // Known before the user has typed anything.
        let link = folder.join(first.file_name().unwrap_or_default());
        let problem = self.files.link_problem(first, &link).map(String::from);
        let mut place = self.other_folder();
        let label = match &sources[..] {
            [one] => {
                place.push_str(&one.file_name().unwrap_or_default().to_string_lossy());
                format!("Link to {} as:", describe(&sources))
            }
            _ => format!("Links to {} in:", describe(&sources)),
        };
        let dialog = LinkDialog::new(sources, label, &place, problem);
        self.dialog = Some(Dialog::Link(dialog));
    }

    /// What creating the links takes, or why the typed place can't be used.
    fn link_request(&self, d: &LinkDialog) -> Result<Request, String> {
        let text = d.place.text();
        let path = self.typed_destination(text)?;
        let named = |source: &PathBuf| {
            !text.ends_with(std::path::is_separator) && path.file_name() == source.file_name()
        };
        let destination = match &d.sources[..] {
            // What the dialog suggests is the name of the link, also if there is a folder with it.
            [one] if named(one) => Destination::Exact(path),
            sources => self.destination(text, path, sources),
        };
        if let Some(first) = d.sources.first() {
            let link = destination.place_of(first);
            if let Some(problem) = self.files.link_problem(first, &link) {
                return Err(problem.into());
            }
            // For a server and for several links, the operation finds out.
            if d.sources.len() == 1
                && !address::is_remote(&link)
                && self.files.metadata(&link, false).is_ok()
            {
                return Err(NAME_EXISTS.into());
            }
        }
        let kind = OpKind::Link { relative: d.relative };
        Ok(Request { kind, sources: d.sources.clone(), destination: Some(destination) })
    }

    fn confirm_delete(&mut self, kind: OpKind) {
        let sources = self.panel().targets();
        if sources.is_empty() {
            return;
        }
        // A ZIP file has no Trash.
        let inside = self.in_archive();
        let remote = self.in_remote();
        let kind = if inside || remote { OpKind::Delete } else { kind };
        const SHOWN: usize = 6;
        let mut lines = vec![if kind == OpKind::Trash {
            format!("Move {} to the {TRASH}?", describe(&sources))
        } else {
            format!("Permanently delete {}? This can't be undone.", describe(&sources))
        }];
        if sources.len() > 1 {
            lines.push(String::new());
            let name = |p: &PathBuf| display(p.file_name().unwrap_or_default());
            lines.extend(sources.iter().take(SHOWN).map(name));
            if sources.len() > SHOWN {
                lines.push(format!("… and {} more", sources.len() - SHOWN));
            }
        }
        if inside {
            lines.extend([String::new(), format!("A ZIP file has no {TRASH}.")]);
        }
        if remote {
            lines.extend([String::new(), "Files on a server are deleted permanently.".into()]);
        }
        let permanent = kind == OpKind::Delete;
        let label = if permanent { "Delete permanently" } else { commands::MOVE_TO_TRASH };
        let hotkey = if permanent { 'd' } else { 't' };
        self.dialog = Some(Dialog::Choice(Choice {
            title: if permanent { "Delete permanently" } else { TRASH }.into(),
            lines,
            buttons: vec![
                button(label, hotkey, Reply::Start(kind, sources)),
                button("Cancel", 'c', Reply::Close),
            ],
            // Enter alone must not delete anything for good.
            focus: usize::from(permanent),
            vertical: false,
            danger: permanent,
        }));
    }

    // --- Places ---

    /// Shows the favorites and volumes, with the focus on a row or else on where the panel is.
    /// Doesn't look at the favorites' folders, because a file server that doesn't respond would
    /// block the menu.
    pub fn open_places(&mut self, panel: usize, focus: Option<usize>) {
        let mut problems = Vec::new();
        // Another tfm, or the user, may have changed them.
        let settings = self.config.as_ref().map(|path| {
            config::load(path).unwrap_or_else(|e| {
                problems.push(format!("Settings not used: {}", display(e.as_ref())));
                Config::default()
            })
        });
        let favorites = settings.unwrap_or_default().favorites;
        let volumes = self.platform.volumes().unwrap_or_else(|e| {
            problems.push(format!("Volumes can't be listed: {e}"));
            Vec::new()
        });
        let here = self.panels[panel].panel.path();
        // Volumes can be mounted inside each other, so the longest path is the current one.
        let volume = || {
            (0..volumes.len())
                .filter(|&i| here.starts_with(&volumes[i].path))
                .max_by_key(|&i| volumes[i].path.as_os_str().len())
                .map(|i| favorites.len() + i)
        };
        let servers = favorites.len() + volumes.len();
        let focus = focus
            .or_else(|| favorites.iter().position(|f| expand_home(&f.path) == here))
            .or_else(|| address::is_remote(here).then_some(servers))
            .or_else(volume)
            .unwrap_or(0)
            .min(servers);
        self.dialog = Some(Dialog::Places(Places { panel, favorites, volumes, focus, problems }));
    }

    fn places_action(&mut self, panel: usize, action: PlacesAction) {
        match action {
            PlacesAction::Close => {}
            PlacesAction::Open(path) => {
                self.active = panel;
                self.open_dir(&path);
            }
            PlacesAction::Servers => self.open_servers(panel, true, None),
            PlacesAction::Add => {
                let path = self.panels[panel].panel.path().to_path_buf();
                let Some(text) = shorten_home(&path) else {
                    let text = "This folder's name can't be saved in the settings.";
                    return self.message("Error", format!("{}\n{text}", address::show(&path)));
                };
                self.change_favorites(panel, |list| {
                    let known = list.iter().position(|f| expand_home(&f.path) == path);
                    known.or_else(|| {
                        list.push(Favorite::new(text));
                        Some(list.len() - 1)
                    })
                });
            }
            PlacesAction::Rename(favorite) => {
                let label = format!("Name for {}:", display(favorite.path.as_ref()));
                let name = favorite.name.clone();
                self.ask(
                    "Rename favorite",
                    label,
                    &name,
                    Purpose::FavoriteName { panel, favorite },
                );
            }
            PlacesAction::Remove(favorite) => self.change_favorites(panel, |list| {
                let i = list.iter().position(|f| *f == favorite)?;
                list.remove(i);
                Some(i)
            }),
            PlacesAction::Move { favorite, down } => self.change_favorites(panel, |list| {
                let i = list.iter().position(|f| *f == favorite)?;
                let to = if down { i + 1 } else { i.saturating_sub(1) };
                let to = to.min(list.len() - 1);
                list.swap(i, to);
                Some(to)
            }),
        }
    }

    /// Without a name, the favorite gets the default one.
    fn rename_favorite(&mut self, panel: usize, favorite: &Favorite, name: String) {
        self.change_favorites(panel, |list| {
            let i = list.iter().position(|f| f == favorite)?;
            list[i].name =
                if name.is_empty() { Favorite::new(favorite.path.clone()).name } else { name };
            Some(i)
        });
    }

    /// Changes the favorites in the file and shows the menu again, with the focus on the row that
    /// `change` returns.
    fn change_favorites(
        &mut self,
        panel: usize,
        change: impl FnOnce(&mut Vec<Favorite>) -> Option<usize>,
    ) {
        let mut focus = None;
        let save = |path: &Path| config::change_favorites(path, |list| focus = change(list));
        match self.save(save) {
            Ok(()) => self.open_places(panel, focus),
            Err(text) => self.message("Error", text),
        }
    }

    fn sort_menu(&mut self) {
        let item = |label, key, sort| button(label, key, Reply::Sort(sort));
        let buttons = vec![
            item("Name", 'n', SortKey::Name),
            item("Extension", 'e', SortKey::Extension),
            item("Modified", 'm', SortKey::Modified),
            item("Size", 's', SortKey::Size),
            item("Unsorted", 'u', SortKey::Unsorted),
        ];
        let sort = self.panel().sort;
        let current = |b: &crate::dialog::Button| matches!(b.reply, Reply::Sort(k) if k == sort);
        self.dialog = Some(Dialog::Choice(Choice {
            title: "Sort by".into(),
            lines: vec!["Choose the current order again to reverse it.".into()],
            focus: buttons.iter().position(current).unwrap_or(0),
            buttons,
            vertical: true,
            danger: false,
        }));
    }

    // --- Settings ---

    fn open_settings(&mut self) {
        let before = self.theme.clone();
        self.dialog = Some(Dialog::Settings(Settings {
            focus: SettingsFocus::Theme,
            before,
            check_for_updates: self.check_for_updates,
        }));
    }

    /// Goes through the terminal's own colours and then all themes, around the end.
    fn next_theme(&mut self, back: bool) {
        let themes = theme::built_in();
        let count = themes.len() + 1;
        let current = self.theme.as_ref().and_then(|t| themes.iter().position(|o| o == t));
        let now = current.map_or(0, |i| i + 1);
        let next = if back { now + count - 1 } else { now + 1 } % count;
        self.theme = next.checked_sub(1).map(|i| themes[i].clone());
    }

    fn save_settings(&mut self, check_for_updates: bool) {
        let changed =
            std::mem::replace(&mut self.check_for_updates, check_for_updates) != check_for_updates;
        if !check_for_updates {
            self.updates.stop_announcing();
        }
        let name = self.theme.as_ref().map_or(theme::TERMINAL, |t| &t.name);
        let result = self.save(|path| {
            config::save_theme(path, name)?;
            if changed { config::save_check_for_updates(path, check_for_updates) } else { Ok(()) }
        });
        if let Err(text) = result {
            self.message("Error", format!("{text}\nThe settings stay until you quit TFM."));
        }
    }

    /// Changes the configuration file, or returns what to tell the user.
    pub fn save(&self, change: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
        let (place, result) = match &self.config {
            Some(path) => (address::show(path), change(path)),
            None => ("The settings".into(), Err("tfm can't tell where your folder is".into())),
        };
        result.map_err(|e| format!("{place}\nNot saved: {e}."))
    }

    // --- Dialogs ---

    fn dialog_key(&mut self, key: KeyEvent) -> Option<Effect> {
        // Where Cancel is the only button. Not Enter, which often opened the dialog: pressed once
        // too often, it would stop what the user has just started.
        let cancels = matches!(key.code, KeyCode::Esc | KeyCode::Char(' '));
        match self.dialog.as_mut()? {
            Dialog::Opening => {
                if cancels {
                    self.stop_opening();
                }
            }
            Dialog::Connecting => {
                if cancels {
                    self.stop_trip();
                }
            }
            Dialog::CheckingUpdates => {
                if cancels {
                    self.dialog = None;
                }
            }
            Dialog::Secret(d) => match d.key(key) {
                None => {}
                Some(Pressed::Cancel) => self.stop_trip(),
                Some(Pressed::Ok) => {
                    let (secret, save) = (Secret(d.input.text().into()), d.save);
                    self.answer_server(secret, save);
                }
            },
            Dialog::Progress(id, focus) => {
                let id = *id;
                let jobs = self.jobs.len();
                let job = self.jobs.iter().find(|r| r.id == id);
                let unpacking = job.is_some_and(|r| r.unpacked.is_some());
                match focus.key(ProgressFocus::buttons(unpacking, jobs), key) {
                    None => {}
                    Some(ProgressFocus::Background) => self.dialog = None,
                    Some(ProgressFocus::Cancel) => self.cancel_job(id),
                    Some(ProgressFocus::Next) => {
                        let i = self.jobs.iter().position(|r| r.id == id).unwrap_or(0);
                        let next = self.jobs.get((i + 1) % jobs.max(1)).map(|r| r.id);
                        if let Some(next) = next {
                            self.show_job(next);
                        }
                    }
                }
            }
            Dialog::Settings(settings) => match settings.key(key) {
                None => {}
                Some(SettingsAction::Theme { back }) => self.next_theme(back),
                Some(SettingsAction::Save) => {
                    let check_for_updates = settings.check_for_updates;
                    self.dialog = None;
                    self.save_settings(check_for_updates);
                }
                Some(SettingsAction::Cancel) => {
                    self.theme = settings.before.take();
                    self.dialog = None;
                }
            },
            Dialog::Choice(choice) => {
                if let Some(reply) = choice.key(key) {
                    self.dialog = None;
                    return self.reply(reply);
                }
            }
            Dialog::Palette(palette) => match palette.key(key) {
                None => {}
                Some(PaletteAction::Close) => self.dialog = None,
                Some(PaletteAction::Run(action)) => {
                    self.dialog = None;
                    return self.act(action);
                }
            },
            Dialog::Places(places) => {
                let panel = places.panel;
                if let Some(action) = places.key(key) {
                    self.dialog = None;
                    self.places_action(panel, action);
                }
            }
            Dialog::Servers(servers) => {
                let (panel, from_places) = (servers.panel, servers.from_places);
                if let Some(action) = servers.key(key) {
                    self.servers_action(panel, from_places, action);
                }
            }
            Dialog::ServerForm(form) => {
                if let Some(action) = form.key(key) {
                    self.form_action(action);
                }
            }
            Dialog::Transfer(d) => match d.key(key) {
                None => {}
                Some(TransferAction::Cancel) => self.dialog = None,
                Some(TransferAction::Start) => {
                    let text = d.target.text().to_string();
                    let zip = d.zip;
                    let path = self.typed_destination(&text).and_then(|path| {
                        if zip && address::is_remote(&path) {
                            let text = "tfm can't create a ZIP file on a server.";
                            return Err(text.into());
                        }
                        if zip && self.is_in_archive(&path, &text) {
                            return Err("tfm can't create a ZIP file inside another one.".into());
                        }
                        if zip {
                            let file = zip_path(&text, path.clone());
                            self.files.check_name(&file).map_err(|e| e.to_string())?;
                        }
                        Ok(path)
                    });
                    // It stays open with a problem, so that nothing has to be typed again.
                    match (&mut self.dialog, path) {
                        (Some(Dialog::Transfer(d)), Err(problem)) => d.problem = Some(problem),
                        (dialog, Ok(path)) => {
                            if let Some(Dialog::Transfer(d)) = dialog.take() {
                                self.start_transfer(d, &text, path);
                            }
                        }
                        _ => {}
                    }
                }
            },
            Dialog::Link(d) => match d.key(key) {
                None => {}
                Some(Pressed::Cancel) => self.dialog = None,
                Some(Pressed::Ok) => {
                    let Some(Dialog::Link(mut d)) = self.dialog.take() else { return None };
                    match self.link_request(&d) {
                        Ok(request) => self.start_job(request, None),
                        // It stays open, so that nothing has to be typed again.
                        Err(problem) => {
                            d.problem = Some(problem);
                            self.dialog = Some(Dialog::Link(d));
                        }
                    }
                }
            },
            Dialog::Input(d) => match d.key(key) {
                None => {}
                Some(Pressed::Cancel) => {
                    let purpose = match self.dialog.take() {
                        Some(Dialog::Input(d)) => Some(d.purpose),
                        _ => None,
                    };
                    if let Some(Purpose::Password { .. }) = purpose {
                        self.stop_opening();
                    }
                    if let Some(Purpose::JobPassword(id)) = purpose {
                        self.cancel_job(id);
                    }
                    if let Some(Purpose::FavoriteName { panel, favorite }) = purpose {
                        self.open_places(panel, None);
                        if let Some(Dialog::Places(p)) = &mut self.dialog {
                            let row = p.favorites.iter().position(|f| *f == favorite);
                            p.focus = row.unwrap_or(p.focus);
                        }
                    }
                }
                Some(Pressed::Ok) => {
                    if let Some(Dialog::Input(d)) = self.dialog.take() {
                        self.submit(d);
                    }
                }
            },
        }
        None
    }

    fn reply(&mut self, reply: Reply) -> Option<Effect> {
        match reply {
            // For a job's question this means "later": it stays in the background.
            Reply::Close if self.server_asks() => self.stop_trip(),
            Reply::Close => {}
            Reply::RemoveServer(server) => self.remove_server(&server),
            Reply::Servers { panel, from_places, name } => {
                self.open_servers(panel, from_places, Some(&name));
            }
            Reply::TrustServer => self.answer_server(Secret("yes".into()), None),
            Reply::Update(version) => return self.install_update(version),
            Reply::GitStage(root, section, files) => self.stage_or_unstage(root, section, files),
            Reply::GitCommitAll => return self.commit(true),
            Reply::GitPublish(remote) => return self.publish(&remote),
            Reply::Quit => return Some(Effect::Quit),
            Reply::Sort(key) => self.panel_mut().sort_by(key),
            Reply::Start(kind, sources) => {
                self.start_job(Request { kind, sources, destination: None }, None);
            }
            Reply::Answer(id, answer) => self.answer(id, answer),
            Reply::Reconnect(id, server) => self.connect_then(&server, AfterConnecting::Retry(id)),
            Reply::AskName(id) => {
                let question = self.job(id).and_then(|r| r.question.as_ref());
                let taken = question.and_then(|q| match q {
                    Question::Conflict { destination, .. } => Some(destination),
                    Question::ArchiveExists { path, .. } => Some(path),
                    Question::Password { .. } | Question::Error { .. } => None,
                });
                if let Some(path) = taken {
                    let name = self.free_name(path);
                    self.ask("Rename", "New name:".into(), &name, Purpose::ConflictName(id));
                }
            }
        }
        None
    }

    fn submit(&mut self, d: InputDialog) {
        let text = d.input.text().to_string();
        match d.purpose {
            Purpose::ViewerSearch => return self.viewer_search(text, false),
            Purpose::ConflictName(id) => {
                let one_name = Path::new(&text).file_name().is_some_and(|n| n == text.as_str());
                let question = self.job(id).and_then(|r| r.question.as_ref());
                let archive = matches!(question, Some(Question::ArchiveExists { .. }));
                if one_name {
                    // Without the ending, tfm couldn't go inside.
                    let end = if archive && !is_zip_name(Path::new(&text)) { ".zip" } else { "" };
                    let text = text + end;
                    self.answer(id, Answer::Rename(text.into()));
                } else {
                    // Not a usable name: ask the question again.
                    self.show_job(id);
                }
                return;
            }
            Purpose::FavoriteName { panel, favorite } => {
                return self.rename_favorite(panel, &favorite, text.trim().into());
            }
            Purpose::JobPassword(id) => {
                // Nothing typed: ask again.
                return match text.is_empty() {
                    true => self.show_job(id),
                    false => self.answer(id, Answer::Password(Secret(text))),
                };
            }
            Purpose::Password { archive, path } => {
                // Nothing typed: ask again.
                let password = Some(text).filter(|t| !t.is_empty());
                return self.enter_archive(path, archive, password);
            }
            _ if text.is_empty() => return,
            _ => {}
        }
        match d.purpose {
            Purpose::Rename(source) => match self.typed_destination(&text) {
                Ok(path) => self.transfer(OpKind::Move, vec![source], &text, path),
                Err(problem) => self.message("Error", problem),
            },
            Purpose::MakeDir => {
                let path = self.without_dots(self.place(&text));
                let remote = address::is_remote(&path);
                if remote || self.files.is_inside(&path) {
                    // For a server, the operation finds out.
                    if !remote && self.files.metadata(&path, false).is_ok() {
                        return self.message("Error", NAME_EXISTS);
                    }
                    let request =
                        Request { kind: OpKind::MakeDir, sources: vec![path], destination: None };
                    return self.start_job(request, None);
                }
                let result = if path.symlink_metadata().is_ok() {
                    Err(io::Error::new(io::ErrorKind::AlreadyExists, NAME_EXISTS))
                } else {
                    std::fs::create_dir_all(&path)
                };
                if let Err(e) = result {
                    self.error(&path, &e);
                    return;
                }
                self.reload();
                self.move_to_new(&path);
            }
            Purpose::Mask { mode, folders } => {
                if let Some(mask) = Mask::parse(&text) {
                    let n = self.panel_mut().select_mask(&mask, mode, folders);
                    let what = match mode {
                        MaskMode::Select => "selected",
                        MaskMode::Deselect => "deselected",
                        MaskMode::Invert => "inverted",
                    };
                    self.notice = Some(format!("{n} {what}"));
                }
            }
            Purpose::ViewerSearch
            | Purpose::ConflictName(_)
            | Purpose::FavoriteName { .. }
            | Purpose::Password { .. }
            | Purpose::JobPassword(_) => {}
        }
    }

    /// A name like this one that isn't taken.
    fn free_name(&self, path: &Path) -> String {
        let part =
            |p: Option<&std::ffi::OsStr>| p.unwrap_or_default().to_string_lossy().into_owned();
        let stem = part(path.file_stem());
        let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        // Asking a server could take long, but a panel may show what is there.
        let shown = self.panels.iter().find(|v| Some(v.panel.path()) == path.parent());
        let taken = |name: &str| match address::is_remote(path) {
            true => shown.is_some_and(|v| v.panel.has(name.as_ref())),
            false => self.files.metadata(&path.with_file_name(name), false).is_ok(),
        };
        (2u32..).map(|n| format!("{stem} ({n}){ext}")).find(|name| !taken(name)).unwrap_or(stem)
    }

    /// Moves the cursor to a new folder, or to the one that holds it, if the panel shows it.
    pub fn move_to_new(&mut self, path: &Path) {
        let base = self.panel().path().to_path_buf();
        if let Some(name) = path.strip_prefix(&base).ok().and_then(|p| p.iter().next()) {
            self.panel_mut().move_to_name(name);
        }
    }

    /// Resolves ".." in a path that touches a ZIP file, because only tfm knows what it means there.
    fn without_dots(&self, path: PathBuf) -> PathBuf {
        if self.files.archive_of(&path).is_some() { normalize(&path) } else { path }
    }

    /// The place that a typed destination means, or why it can't be used.
    fn typed_destination(&self, text: &str) -> Result<PathBuf, String> {
        if text.is_empty() {
            return Err("Type a destination.".into());
        }
        Ok(self.without_dots(self.place(text)))
    }

    fn start_transfer(&mut self, d: TransferDialog, text: &str, path: PathBuf) {
        if !d.zip {
            return self.transfer(d.kind, d.sources, text, path);
        }
        let protection = d.protection();
        let destination = Some(Destination::Zip { path: zip_path(text, path), protection });
        self.start_job(Request { kind: d.kind, sources: d.sources, destination }, None);
    }

    fn transfer(&mut self, kind: OpKind, sources: Vec<PathBuf>, text: &str, path: PathBuf) {
        let destination = self.destination(text, path, &sources);
        self.start_job(Request { kind, sources, destination: Some(destination) }, None);
    }

    /// Decides whether the typed destination is a folder to put things in or a new name.
    fn destination(&self, text: &str, path: PathBuf, sources: &[PathBuf]) -> Destination {
        if address::is_remote(&path) {
            // The operation looks at the server.
            return match sources {
                [one] if *one == path => Destination::Exact(path),
                [_] if !text.ends_with(std::path::is_separator) => Destination::Typed(path),
                _ => Destination::Into(path),
            };
        }
        let single = match sources {
            // "photos" to "Photos" finds the folder itself, but means its new name.
            [one] if *one == path || self.platform.same_file(one, &path) => {
                return Destination::Exact(path);
            }
            [_] => true,
            _ => false,
        };
        let folder = text.ends_with(std::path::is_separator)
            || self.files.metadata(&path, true).is_ok_and(|m| m.is_dir());
        if single && !folder { Destination::Exact(path) } else { Destination::Into(path) }
    }

    // --- Viewer ---

    fn viewer_key(&mut self, key: KeyEvent) {
        let (width, height) = self.view_size;
        let Some(state) = self.viewer.as_mut() else { return };
        state.notice = None;
        let rendered = state.is_rendered(self.rendered);
        let drawn = state.drawing(self.rendered, &self.images).is_some();
        let v = &mut state.viewer;
        let page = height.max(2) as isize - 1;
        match key.code {
            KeyCode::F(5) | KeyCode::Char('5' | 'r' | ']') => self.toggle_rendered(),
            // There is only one picture, and no text in it.
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Char(' ')
                if drawn => {}
            KeyCode::F(2 | 7) | KeyCode::Char('2' | 'w' | '7' | '/' | 'n' | 'N') if drawn => {
                state.notice = Some("This works in the source view. F5 goes there".into());
            }
            KeyCode::Up if rendered => state.page.scroll(-1),
            KeyCode::Down if rendered => state.page.scroll(1),
            KeyCode::PageUp if rendered => state.page.scroll(-page),
            KeyCode::PageDown | KeyCode::Char(' ') if rendered => state.page.scroll(page),
            KeyCode::Home if rendered => state.page.top = 0,
            KeyCode::End if rendered => state.page.top = usize::MAX / 2,
            KeyCode::Left | KeyCode::Right if rendered => {}
            KeyCode::F(2) | KeyCode::Char('2' | 'w') if rendered => {
                state.notice = Some("The rendered view always wraps".into());
            }
            KeyCode::F(4) | KeyCode::Char('4' | 'h') if rendered => {
                v.toggle_hex();
                v.go_to(state.page.offset(), width, height);
                v.found = None;
            }
            KeyCode::Up => v.scroll(-1, width, height),
            KeyCode::Down => v.scroll(1, width, height),
            KeyCode::PageUp => v.scroll(-page, width, height),
            KeyCode::PageDown | KeyCode::Char(' ') => v.scroll(page, width, height),
            KeyCode::Home => v.to_start(),
            KeyCode::End => v.to_end(width, height),
            KeyCode::Left => v.left = v.left.saturating_sub(8),
            KeyCode::Right if !v.wrap && !v.hex => v.left += 8,
            KeyCode::F(2) | KeyCode::Char('2' | 'w') => v.toggle_wrap(),
            KeyCode::F(4) | KeyCode::Char('4' | 'h') => {
                v.toggle_hex();
                // Back in the rendered view.
                if state.is_rendered(self.rendered) {
                    state.page.go_to(state.viewer.top());
                }
            }
            // macOS keeps Ctrl+F7 for itself, unless that is turned off.
            KeyCode::F(7) if !key.modifiers.is_empty() => {
                let (ctrl_shift, alt) =
                    (KeyModifiers::CONTROL | KeyModifiers::SHIFT, KeyModifiers::ALT);
                let backwards = key.modifiers.contains(ctrl_shift) || key.modifiers.contains(alt);
                self.viewer_search_again(backwards);
            }
            KeyCode::F(7) | KeyCode::Char('7' | '/') => {
                let last = state.last_search.clone();
                self.ask("Search", "Find text:".into(), &last, Purpose::ViewerSearch);
            }
            KeyCode::Char(c @ ('n' | 'N')) => self.viewer_search_again(c == 'N'),
            KeyCode::F(3 | 10) | KeyCode::Esc | KeyCode::Char('q' | '3' | '0') => {
                self.viewer = None;
            }
            _ => {}
        }
    }

    /// Finds the next or previous match of the last search, or asks what to search for.
    fn viewer_search_again(&mut self, backwards: bool) {
        let Some(state) = &self.viewer else { return };
        let last = state.last_search.clone();
        if last.is_empty() {
            self.ask("Search", "Find text:".into(), "", Purpose::ViewerSearch);
        } else {
            self.viewer_search(last, backwards);
        }
    }

    fn viewer_search(&mut self, text: String, backwards: bool) {
        let width = self.view_size.0;
        let rendered = self.rendered;
        let Some(state) = self.viewer.as_mut() else { return };
        if text.is_empty() {
            return;
        }
        if text != state.last_search {
            state.viewer.found = None;
            state.page.forget_match();
        }
        let found = if state.is_rendered(rendered) {
            Ok(state.page.search(&text, backwards))
        } else {
            // Between blocks of a long search, look whether the user pressed Esc.
            let mut stopped = false;
            state.viewer.search(&text, width, backwards, || {
                while event::poll(Duration::ZERO).unwrap_or(false) {
                    if let Ok(Event::Key(k)) = event::read() {
                        stopped |= k.code == KeyCode::Esc;
                    }
                }
                !stopped
            })
        };
        state.has_match = matches!(found, Ok(Search::Found | Search::Continued));
        state.notice = match found {
            Ok(Search::Found) => None,
            Ok(Search::Continued) if backwards => Some("Continued from the end".into()),
            Ok(Search::Continued) => Some("Continued from the top".into()),
            Ok(Search::NotFound) => Some("Not found".into()),
            Ok(Search::Stopped) => Some("Search stopped".into()),
            Err(e) => Some(e.to_string()),
        };
        state.last_search = text;
    }
}

const NO_IMAGES: &str = "This terminal can't show images";
const NO_RENDERED_VIEW: &str = "Only Markdown and SVG files have a rendered view";

/// Why a file in the viewer has no rendered view.
fn no_rendering(path: &Path, size: u64) -> String {
    if (render::renderer(path).is_some() || svg::is_svg(path)) && size > render::MAX_BYTES {
        "Files over 4 MB are shown only as source".into()
    } else {
        NO_RENDERED_VIEW.into()
    }
}

fn describe(sources: &[PathBuf]) -> String {
    match sources {
        [one] => format!("\"{}\"", display(one.file_name().unwrap_or_default())),
        many => format!("{} items", many.len()),
    }
}

/// "name (2).ext", with the first number that isn't taken.
pub fn password_label(archive: &Path, wrong: bool) -> String {
    let name = display(archive.file_name().unwrap_or_default());
    if wrong {
        format!("Wrong password. Try again for \"{name}\":")
    } else {
        format!("Password for \"{name}\":")
    }
}

fn home() -> Option<PathBuf> {
    std::env::home_dir()
}

/// The path that the user means, without `~`.
pub fn expand_home(text: &str) -> PathBuf {
    let text = &*address::typed(text);
    match (text.strip_prefix('~'), home()) {
        (Some(""), Some(home)) => home,
        (Some(rest), Some(home)) if rest.starts_with(std::path::is_separator) => {
            home.join(&rest[1..])
        }
        _ => text.into(),
    }
}

/// The opposite of [`expand_home`], or `None` if the path isn't text.
fn shorten_home(path: &Path) -> Option<String> {
    if address::is_remote(path) {
        return path.to_str().map(|_| address::text(path));
    }
    let below = home().and_then(|home| Some(path.strip_prefix(home).ok()?.to_path_buf()));
    match below {
        Some(p) if p.as_os_str().is_empty() => Some("~".into()),
        Some(p) => Some(format!("~{MAIN_SEPARATOR}{}", p.to_str()?)),
        None => path.to_str().map(Into::into),
    }
}

/// Resolves "." and ".." by text, as the shell's `cd` does.
pub fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// Recognizes a plain `cd`. Anything with shell syntax goes to the shell instead.
fn parse_cd(line: &str) -> Option<String> {
    let rest = line.strip_prefix("cd")?;
    if rest.is_empty() {
        return Some("~".into());
    }
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let rest = rest.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = rest.strip_prefix(quote).and_then(|r| r.strip_suffix(quote))
            && !inner.contains([quote, '$', '`'])
        {
            return Some(inner.into());
        }
    }
    if rest.contains(['&', '|', ';', '<', '>', '$', '`', '"', '\'', '*', '?', '(']) {
        return None;
    }
    if cfg!(windows) {
        return Some(rest.into());
    }
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        out.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    Some(out)
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
