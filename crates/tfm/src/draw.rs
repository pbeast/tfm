//! Drawing. Uses only the terminal's own colours, so it follows light and dark ones. With a theme,
//! `paint` replaces them at the end.

use crate::app::{App, PanelView, PreviewView, RunningJob};
use crate::commands::key_name;
use crate::dialog::{
    Choice, Dialog, InputDialog, InputFocus, Pressed, ProgressFocus, Purpose, SecretDialog,
    Settings, SettingsFocus,
};
use crate::draw_git::{draw_git_panel, prompt_line};
use crate::format::{fit, full_time, short_time, shorten, size};
use crate::images::Images;
use crate::input::TextInput;
use crate::link::{LinkDialog, LinkFocus};
use crate::paint::{self, Part};
use crate::palette::Palette;
use crate::places::{Places, click_key};
use crate::servers::{Field, Group, ServerForm, Servers, TEXT_FIELDS};
use crate::transfer::{TransferDialog, TransferFocus};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Position, Rect, Size};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Clear, Gauge, Padding, Paragraph, Wrap};
use std::path::Path;
use tfm_core::files::FileKind;
use tfm_core::highlight;
use tfm_core::mask::MaskMode;
use tfm_core::ops::OpKind;
use tfm_core::pack::Encryption;
use tfm_core::panel::{Entry, Kind, SortKey, display};
use tfm_core::preview::{Content, FolderInfo, MAX_BYTES, Piece, Preview};
use tfm_core::secrets::STORE_NAME;
use tfm_core::sftp::address;
use tfm_core::svg::Drawing;
use tfm_core::theme::{TERMINAL, Theme};
use tfm_core::viewer::Row;
use unicode_width::UnicodeWidthStr;

pub const ACCENT: Color = Color::Cyan;
pub const CURSOR: Style = Style::new().fg(Color::Black).bg(Color::Cyan);
pub const DIM: Style = Style::new().fg(Color::DarkGray);

const RENDERED: &str = "rendered";
const SOURCE: &str = "source";

const SIZE_WIDTH: usize = 6;
const TIME_WIDTH: usize = 12;

pub fn draw(f: &mut Frame, app: &mut App) {
    let parts = if app.viewer.is_some() { draw_viewer(f, app) } else { draw_main(f, app) };
    if let Some(theme) = &app.theme {
        for (place, part) in parts {
            paint::apply(f.buffer_mut(), place, part, theme, app.truecolour);
        }
    }
    if app.dialog.is_some() {
        // Nothing under a dialog can be clicked.
        app.buttons.clear();
    }
    let show = cursor(app);
    match &mut app.dialog {
        None => {}
        Some(Dialog::Palette(p)) => app.buttons = draw_palette(f, p, show),
        Some(Dialog::Input(d)) => app.buttons = draw_input(f, d, show),
        Some(Dialog::Transfer(d)) => app.buttons = draw_transfer(f, d, show),
        Some(Dialog::Link(d)) => app.buttons = draw_link(f, d, show),
        Some(Dialog::Choice(c)) => app.buttons = draw_choice(f, c),
        Some(Dialog::Settings(s)) => app.buttons = draw_settings(f, s, app.theme.as_ref()),
        Some(Dialog::Places(p)) => app.buttons = draw_places(f, p),
        Some(Dialog::Servers(s)) => app.buttons = draw_servers(f, s),
        Some(Dialog::ServerForm(form)) => app.buttons = draw_server_form(f, form, show),
        Some(Dialog::Opening) => {
            if let Some(opening) = &app.opening {
                app.buttons = draw_opening(f, &opening.archive);
            }
        }
        Some(Dialog::CheckingUpdates) => app.buttons = draw_checking(f),
        Some(Dialog::Connecting) => {
            if let Some(server) = app.remote.waiting_for() {
                let connected = app.files.remotes().is_connected(server);
                app.buttons = draw_connecting(f, server, connected);
            }
        }
        Some(Dialog::Secret(d)) => app.buttons = draw_secret(f, d, show),
        Some(Dialog::Progress(id, focus)) => {
            let (id, focus) = (*id, *focus);
            if let Some(r) = app.job(id) {
                app.buttons = draw_progress(f, r, app.jobs.len(), focus);
            }
        }
    }
    if let Some(theme) = &app.theme {
        // Everything else already has its colours.
        let all = f.area();
        paint::apply(f.buffer_mut(), all, Part::Dialog, theme, app.truecolour);
    }
}

/// Returns the parts of the screen, for the theme.
fn draw_main(f: &mut Frame, app: &mut App) -> Vec<(Rect, Part)> {
    let status = status_line(app);
    let [panels, status_area, command, keys] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(u16::from(status.is_some())),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(f.area());
    let halves: [Rect; 2] = Layout::horizontal([Constraint::Fill(1); 2]).areas(panels);
    app.page = halves[0].height.saturating_sub(4) as usize;
    let mut switch = None;
    let show = cursor(app);
    for (i, area) in halves.into_iter().enumerate() {
        if i != app.active && app.git_view.is_some() {
            // Covered, so nothing there can be clicked.
            app.panels[i].list = Rect::default();
            app.panels[i].sort_label = Rect::default();
            draw_git_panel(f, app, area, show);
            continue;
        }
        let git_focused = app.git_focused();
        match &mut app.preview {
            Some(view) if i != app.active => {
                // Covered by the preview, so nothing there can be clicked.
                app.panels[i].list = Rect::default();
                app.panels[i].sort_label = Rect::default();
                switch = draw_preview(f, view, &app.images, app.rendered, area);
                // As if there were always a status line, because every change of size means
                // preparing the picture again.
                view.room.height = view.room.height.saturating_sub(u16::from(status.is_none()));
            }
            preview => {
                let elsewhere = git_focused || preview.as_ref().is_some_and(|v| v.focused);
                let focused = i == app.active && !elsewhere;
                let disconnected = address::split(app.panels[i].panel.path())
                    .is_some_and(|(server, _)| !app.files.remotes().is_connected(&server));
                let view = &mut app.panels[i];
                draw_panel(f, view, i == app.active, focused, disconnected, area);
            }
        }
    }
    if let Some(status) = status {
        f.render_widget(status, status_area);
    }
    draw_command_line(f, app, command);
    let labels = [
        (1, "Palette"),
        (2, "Places"),
        (3, "View"),
        (4, "Edit"),
        (5, "Copy"),
        (6, "Move"),
        (7, "Folder"),
        (8, if cfg!(windows) { "Recycle" } else { "Trash" }),
        (
            9,
            match (app.git_focused(), app.git.flat) {
                (false, _) => "Sort",
                (true, false) => "List",
                (true, true) => "Tree",
            },
        ),
        (10, "Quit"),
    ];
    let labels = labels.each_ref().map(if app.shift { shift_key } else { plain_key });
    app.buttons = draw_keys(f, &labels, keys);
    if let Some(place) = switch {
        app.buttons.push((place, KeyEvent::new(KeyCode::Char(']'), KeyModifiers::CONTROL)));
    }
    vec![
        (panels, Part::Main),
        (status_area, Part::Command),
        (command, Part::Command),
        (keys, Part::Keys),
    ]
}

/// An F-key in the bottom line, and what clicking it does. Without that, it is shown as unavailable.
type KeyLabel = (u8, &'static str, Option<KeyEvent>);

fn plain_key(&(n, label): &(u8, &'static str)) -> KeyLabel {
    (n, label, Some(KeyCode::F(n).into()))
}

/// What the F-key does together with Shift.
fn shift_key(&(n, label): &(u8, &'static str)) -> KeyLabel {
    let label = match n {
        2 => "Git",
        5 => "Link",
        6 => "Rename",
        8 => "Delete",
        9 => "Settings",
        _ => return (n, label, None),
    };
    (n, label, Some(KeyEvent::new(KeyCode::F(n), KeyModifiers::SHIFT)))
}

/// Draws the F-keys and returns where each one can be clicked.
fn draw_keys(f: &mut Frame, labels: &[KeyLabel], area: Rect) -> Vec<(Rect, KeyEvent)> {
    let mut rest = area;
    let mut buttons = Vec::new();
    let room = area.width as usize + 1;
    let width = |labels: &[KeyLabel]| -> usize {
        labels.iter().map(|(n, l, _)| format!("F{n}{l} ").width()).sum()
    };
    let mut labels = labels.to_vec();
    if width(&labels) > room {
        // What a key can do matters more than what it can't do now.
        for (_, label, _) in labels.iter_mut().filter(|(_, _, key)| key.is_none()) {
            *label = "";
        }
    }
    // Leave out spaces if that makes the line fit.
    let text = width(&labels);
    let (before, after) = match labels.len() {
        n if text + 2 * n <= room => (" ", " "),
        n if text + n <= room => ("", " "),
        _ => ("", ""),
    };
    for (n, label, key) in labels {
        let name = Span::from(format!("{before}F{n}{after}")).fg(ACCENT).bold();
        let label = Span::styled(label, if key.is_some() { Style::new() } else { DIM });
        let line = Line::from(vec![name, label, Span::from(" ")]);
        let width = (line.width() as u16).min(rest.width);
        let place = Rect { width, ..rest };
        f.render_widget(line, place);
        buttons.extend(key.map(|key| (place, key)));
        rest.x += width;
        rest.width -= width;
    }
    buttons
}

fn status_line(app: &App) -> Option<Line<'static>> {
    if let Some(text) = &app.quick_find {
        let keys = Span::from("  Ctrl+S next · Ctrl+P previous").style(DIM);
        return Some(Line::from(vec![
            " Find: ".fg(ACCENT).bold(),
            format!("{text}▏").into(),
            keys,
        ]));
    }
    if let Some(r) = app.jobs.iter().find(|r| r.question.is_some()) {
        let text = format!(" {} needs an answer: press Ctrl+B ", title(r.job.kind));
        return Some(Line::from(text).style(Style::new().fg(Color::Black).bg(Color::Yellow)));
    }
    if let Some(n) = &app.notice {
        return Some(Line::from(format!(" {n}")).fg(ACCENT));
    }
    let r = app.jobs.first()?;
    let more = match app.jobs.len() {
        1 => String::new(),
        n => format!(" and {} more", n - 1),
    };
    let percent = percent(r).map(|p| format!(" {p}%")).unwrap_or_default();
    Some(Line::from(format!(" {}{percent}{more} · Ctrl+B to show", title(r.job.kind))).fg(ACCENT))
}

fn title(kind: OpKind) -> &'static str {
    match kind {
        OpKind::Copy => "Copying",
        OpKind::Move => "Moving",
        OpKind::Trash if cfg!(windows) => "Moving to Recycle Bin",
        OpKind::Trash => "Moving to Trash",
        OpKind::Delete => "Deleting",
        OpKind::MakeDir => "Making a folder",
        OpKind::Link { .. } => "Creating links",
    }
}

fn percent(r: &RunningJob) -> Option<u16> {
    let p = r.job.progress();
    // In a ZIP file, deleting copies the rest after all items are done.
    let deleting = r.job.kind == OpKind::Delete && p.items_done < p.items_total;
    let by_items = deleting || p.bytes_total == 0;
    let (done, total) =
        if by_items { (p.items_done, p.items_total) } else { (p.bytes_done, p.bytes_total) };
    (!p.counting && total > 0).then(|| (done as f64 / total as f64 * 100.0).min(100.0) as u16)
}

fn draw_panel(
    f: &mut Frame,
    view: &mut PanelView,
    active: bool,
    focused: bool,
    disconnected: bool,
    area: Rect,
) {
    let panel = &view.panel;
    let border = if focused { Style::new().fg(ACCENT) } else { DIM };
    let inner_width = area.width.saturating_sub(2) as usize;
    let state = if disconnected { " (disconnected)" } else { "" };
    let room = inner_width.saturating_sub(4 + state.len());
    let path = shorten(&address::show(panel.path()), room) + state;
    let title_style = if focused { CURSOR.add_modifier(Modifier::BOLD) } else { Style::new() };
    let sort = match panel.sort {
        SortKey::Name => "name",
        SortKey::Extension => "extension",
        SortKey::Modified => "modified",
        SortKey::Size => "size",
        SortKey::Unsorted => "unsorted",
    };
    let arrow = if panel.reverse { "↑" } else { "↓" };
    let sort = format!(" {sort} {arrow}");
    let hidden = if panel.show_hidden() { " · hidden shown " } else { " " };
    // The title ends just before the corner.
    let end = area.right().saturating_sub(1 + hidden.width() as u16);
    let start = end.saturating_sub(sort.width() as u16).max(area.x + 1);
    view.sort_label =
        Rect::new(start, area.bottom().saturating_sub(1), end.saturating_sub(start), 1);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title_top(Line::from(format!(" {path} ")).style(title_style).centered())
        .title_bottom(Line::from(format!("{sort}{hidden}")).style(DIM).right_aligned());
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [list, footer] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);
    view.list = list;

    let height = list.height as usize;
    view.top = view.top.min(panel.cursor());
    if height > 0 && panel.cursor() >= view.top + height {
        view.top = panel.cursor() + 1 - height;
    }
    view.top = view.top.min(panel.len().saturating_sub(height));

    let width = list.width as usize;
    let lines = panel.entries().enumerate().skip(view.top).take(height).map(|(i, e)| {
        let selected = panel.is_selected(e);
        let on_cursor = active && i == panel.cursor();
        let mut style = entry_style(e);
        if selected {
            style = Style::new().fg(Color::Yellow).bold();
        }
        if on_cursor {
            style = CURSOR;
            if selected {
                style = style.bg(Color::Yellow);
            }
        }
        Line::from(entry_row(e, selected, width)).style(style)
    });
    f.render_widget(Text::from_iter(lines), list);

    let (count, bytes) = panel.selection_summary();
    let line = if count > 0 {
        Line::from(format!(" {count} selected, {} bytes", group(bytes))).fg(Color::Yellow)
    } else {
        let text = panel.current().map(|e| {
            let time = e.modified.map(full_time).unwrap_or_default();
            let what = match e.kind {
                Kind::Parent => return String::new(),
                Kind::Dir => "folder".into(),
                Kind::LinkToDir => "link to folder".into(),
                Kind::LinkToFile => "link".into(),
                Kind::BrokenLink => "broken link".into(),
                Kind::Special => "special file".into(),
                Kind::File => format!("{} bytes", group(e.size)),
            };
            let details = format!("{what}, {time}");
            let room = width.saturating_sub(details.width() + 3);
            format!(" {}  {details}", fit(&e.display_name(), room))
        });
        Line::from(text.unwrap_or_default()).style(DIM)
    };
    f.render_widget(line, footer);
}

/// Returns where to click to switch between source and rendered view.
fn draw_preview(
    f: &mut Frame,
    view: &mut PreviewView,
    images: &Images,
    rendered: bool,
    area: Rect,
) -> Option<Rect> {
    view.area = area;
    let preview = view.preview.as_ref()?;
    let name = preview.path.file_name().unwrap_or(preview.path.as_os_str());
    let room = (area.width as usize).saturating_sub(6);
    let title = format!(" {} ", shorten(&display(name), room));
    let (border, title_style) = if view.focused {
        (Style::new().fg(ACCENT), CURSOR.add_modifier(Modifier::BOLD))
    } else {
        (DIM, Style::new())
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .padding(Padding::horizontal(1))
        .title_top(Line::from(title).style(title_style).centered());
    let inner = block.inner(area);
    view.room = Size::new(inner.width, inner.height);
    let picture = images.visible(inner);
    let (text, note) = preview.with(|content, done| {
        let (lines, note) = match content {
            Content::Text { drawing: Some(Drawing::Pending), .. } if rendered => {
                (Vec::new(), "drawing…".into())
            }
            Content::Text { drawing: Some(Drawing::Ready { width, height, .. }), .. }
                if rendered =>
            {
                (Vec::new(), format!("SVG, {width} × {height} · {RENDERED}"))
            }
            Content::Text { lines, language, cut, rendered: document, drawing } => {
                let cut = if *cut { format!(", first {}", size(MAX_BYTES)) } else { String::new() };
                let mut note = format!("{language}{cut}");
                if document.is_some() {
                    note = format!("{note} · {}", if rendered { RENDERED } else { SOURCE });
                }
                match drawing {
                    Some(Drawing::Failed(_)) => note = format!("{note} · can't be drawn"),
                    Some(_) => note = format!("{note} · {SOURCE}"),
                    None => {}
                }
                let height = inner.height as usize;
                if let Some(document) = document.as_ref().filter(|_| rendered) {
                    view.page.update(document, inner.width as usize, height);
                    let rows = view.page.visible(height);
                    return (rows.iter().map(|r| viewer_line(r, 0)).collect(), note);
                }
                view.top = view.top.min(last_top(lines, inner));
                let shown = lines.iter().skip(view.top).take(height);
                (shown.map(|l| preview_line(l)).collect(), note)
            }
            Content::Folder(info) => {
                let note = if done { "folder" } else { "counting…" };
                (folder_lines(info, preview), note.into())
            }
            Content::Image { format, width, height, picture: decoded, problem } => {
                let about = format!("{format}, {width} × {height}");
                // While it is on its way, show nothing rather than a text that flashes by.
                if picture.is_some() || (images.supported() && !done) || images.is_waiting() {
                    return (Vec::new(), about);
                }
                let mut lines = vec![detail("Image", about.clone())];
                lines.extend(file_lines(preview));
                let why = match problem {
                    Some(p) => format!("Can't show it: {p}"),
                    None if !images.supported() => "This terminal can't show images.".into(),
                    None if decoded.is_some() => String::new(),
                    None => "Can't show it.".into(),
                };
                lines.push(Line::from(why).style(DIM));
                (lines, about)
            }
            Content::Loading => (Vec::new(), "reading…".into()),
            Content::Binary => {
                let text = "No preview for this kind of file.\nF3 shows it byte by byte.";
                let mut lines = file_lines(preview);
                lines.extend(text.lines().map(|l| Line::from(l).style(DIM)));
                (lines, "file".into())
            }
            Content::Remote(meta) => {
                let what = match meta.kind {
                    FileKind::Dir => "folder",
                    FileKind::File => "file",
                    FileKind::Link => "link",
                    FileKind::Special => "special file",
                };
                let mut lines = Vec::new();
                if meta.kind == FileKind::File {
                    lines.push(detail("Size", bytes_text(meta.size)));
                }
                lines.push(detail("Modified", meta.modified.map(full_time).unwrap_or_default()));
                if let Some(mode) = meta.mode {
                    lines.push(detail("Permissions", permissions(mode)));
                }
                if meta.kind == FileKind::File {
                    let text = "On a server, so there is no preview.\nF3 downloads and shows it.";
                    lines.push(Line::default());
                    lines.extend(text.lines().map(|l| Line::from(l).style(DIM)));
                }
                (lines, format!("{what} on a server"))
            }
            Content::NotDownloaded => {
                let text = "Only in the cloud. Open it to download it.";
                let mut lines = file_lines(preview);
                lines.push(Line::from(text).style(DIM));
                (lines, "not downloaded".into())
            }
            Content::Error(e) => {
                (e.lines().map(|l| Line::from(l.to_string())).collect(), "error".into())
            }
        };
        (lines, note)
    });
    let block = block.title_bottom(Line::from(format!(" {note} ")).style(DIM).right_aligned());
    f.render_widget(block, area);
    f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), inner);
    if let Some((protocol, place)) = picture {
        f.render_widget(ratatui_image::Image::new(protocol), place);
    }
    let drawn = matches!(preview.drawing(), Some(Drawing::Ready { .. }));
    if !drawn {
        preview.document()?;
    }
    // The last word in the border, before a space and the corner.
    let word = if rendered { RENDERED } else { SOURCE }.width() as u16;
    let x = area.right().saturating_sub(2 + word).max(area.x);
    Some(Rect::new(x, area.bottom().saturating_sub(1), word, 1).intersection(area))
}

fn syntax_style(s: highlight::Style) -> Style {
    let mut style = Style::new();
    style.fg = s.colour.map(Color::Indexed);
    for (on, modifier) in [
        (s.bold, Modifier::BOLD),
        (s.italic, Modifier::ITALIC),
        (s.underline, Modifier::UNDERLINED),
        (s.strike, Modifier::CROSSED_OUT),
    ] {
        if on {
            style = style.add_modifier(modifier);
        }
    }
    style
}

fn preview_line(pieces: &[Piece]) -> Line<'static> {
    Line::from_iter(pieces.iter().map(|p| Span::styled(p.text.clone(), syntax_style(p.style))))
}

/// The first line to show so that the last ones fill the area.
fn last_top(lines: &[Vec<Piece>], area: Rect) -> usize {
    let mut rows = 0;
    for (i, line) in lines.iter().enumerate().rev() {
        let wrapped = Paragraph::new(preview_line(line)).wrap(Wrap { trim: false });
        rows += wrapped.line_count(area.width).max(1);
        if rows > area.height as usize {
            return (i + 1).min(lines.len() - 1);
        }
    }
    0
}

fn detail(name: &str, value: String) -> Line<'static> {
    Line::from(vec![Span::from(format!("{name:<10}")).style(DIM), value.into()])
}

/// As `ls` shows them, and as `chmod` wants them.
fn permissions(mode: u32) -> String {
    let letters = "rwxrwxrwx".chars().enumerate();
    let text: String =
        letters.map(|(i, c)| if mode & (0o400 >> i) != 0 { c } else { '-' }).collect();
    format!("{text} ({mode:03o})")
}

fn bytes_text(bytes: u64) -> String {
    match bytes {
        0..1000 => format!("{bytes} bytes"),
        _ => format!("{} ({} bytes)", size(bytes), group(bytes)),
    }
}

fn file_lines(preview: &Preview) -> Vec<Line<'static>> {
    let (bytes, modified) = preview.stamp;
    let modified = modified.map(full_time).unwrap_or_default();
    vec![detail("Size", bytes_text(bytes)), detail("Modified", modified), Line::default()]
}

fn folder_lines(info: &FolderInfo, preview: &Preview) -> Vec<Line<'static>> {
    let mut lines = vec![
        detail("Size", bytes_text(info.bytes)),
        detail("Files", group(info.files)),
        detail("Folders", group(info.folders)),
    ];
    if let Some(time) = preview.stamp.1 {
        lines.push(detail("Modified", full_time(time)));
    }
    let notes = [
        (info.unreadable, "couldn't be read"),
        (info.skipped, "not counted: on another volume or only in the cloud"),
    ];
    for (n, note) in notes {
        if n > 0 {
            let folders = if n == 1 { "folder" } else { "folders" };
            lines.push(Line::default());
            lines.push(Line::from(format!("{} {folders} {note}", group(n))).fg(Color::Yellow));
        }
    }
    lines
}

fn entry_style(e: &Entry) -> Style {
    let style = match e.kind {
        Kind::Parent | Kind::Dir => Style::new().fg(Color::Blue).bold(),
        Kind::LinkToDir => Style::new().fg(Color::Magenta).bold(),
        Kind::LinkToFile => Style::new().fg(Color::Magenta),
        Kind::BrokenLink => Style::new().fg(Color::Red),
        Kind::Special => Style::new().fg(Color::Cyan),
        Kind::File if e.executable => Style::new().fg(Color::Green),
        Kind::File => Style::new(),
    };
    if e.hidden { style.fg(Color::DarkGray) } else { style }
}

fn entry_row(e: &Entry, selected: bool, width: usize) -> String {
    let mark = if selected { '✓' } else { ' ' };
    let name = e.display_name();
    let details = 1 + SIZE_WIDTH + 2 + TIME_WIDTH + 1;
    // In a narrow panel the name matters most.
    if width < details + 14 {
        return format!("{mark}{}", fit(&name, width.saturating_sub(1)));
    }
    let size = match e.kind {
        Kind::Parent => "up".into(),
        Kind::Dir | Kind::LinkToDir => "folder".into(),
        _ => size(e.size),
    };
    let time = e.modified.map(short_time).unwrap_or_default();
    format!("{mark}{} {size:>SIZE_WIDTH$}  {time:>TIME_WIDTH$} ", fit(&name, width - details - 1))
}

/// 1234567 as "1 234 567".
fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// How to show the cursor of a text field.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Cursor {
    Terminal,
    /// The terminal has one colour for its cursor, which can be invisible on a theme's background,
    /// so with a theme tfm draws its own.
    Drawn,
    Hidden,
}

fn cursor(app: &App) -> Cursor {
    if app.theme.is_some() { Cursor::Drawn } else { Cursor::Terminal }
}

/// Draws a text field, scrolled so that the cursor is visible, and places the cursor.
pub fn draw_text_input(f: &mut Frame, input: &TextInput, area: Rect, style: Style, show: Cursor) {
    let width = area.width.max(1) as usize;
    let cursor = input.before_cursor().width();
    let scroll = (cursor + 1).saturating_sub(width);
    let text = Paragraph::new(input.text()).style(style).scroll((0, scroll as u16));
    f.render_widget(text, area);
    let place = Position::new(area.x + (cursor - scroll) as u16, area.y);
    match show {
        Cursor::Terminal => f.set_cursor_position(place),
        Cursor::Drawn => {
            if let Some(cell) = f.buffer_mut().cell_mut(place) {
                cell.modifier.insert(Modifier::REVERSED);
            }
        }
        Cursor::Hidden => {}
    }
}

fn draw_command_line(f: &mut Frame, app: &App, area: Rect) {
    let path = address::show(app.panel().path());
    let width = area.width as usize;
    let mut prompt = Line::default();
    if let Some(status) = app.git.status() {
        // At least half of the line is for typing, and the path and the status share the rest.
        let room = (width / 2).saturating_sub(5);
        let status_width = prompt_line(status, room).width();
        let path = shorten(&path, (room - status_width).max(room / 2).min(width / 3));
        let status = prompt_line(status, room - path.width());
        prompt.push_span(Span::from(path + " (").style(DIM));
        prompt.extend(status);
        prompt.push_span(Span::from(")").style(DIM));
    } else {
        prompt.push_span(Span::from(shorten(&path, width / 3)).style(DIM));
    }
    prompt.push_span(Span::from("> ").style(DIM));
    let [left, right] =
        Layout::horizontal([Constraint::Length(prompt.width() as u16), Constraint::Min(1)])
            .areas(area);
    f.render_widget(prompt, left);
    let cursor = match &app.dialog {
        // The dialog's field has the cursor.
        Some(
            Dialog::Input(_)
            | Dialog::Transfer(_)
            | Dialog::Link(_)
            | Dialog::Palette(_)
            | Dialog::Secret(_)
            | Dialog::ServerForm(_),
        ) => Cursor::Hidden,
        None if app.types_message() => Cursor::Hidden,
        _ => cursor(app),
    };
    draw_text_input(f, &app.command, right, Style::new(), cursor);
}

// --- Dialogs ---

fn dialog_area(f: &Frame, width: u16, height: u16) -> Rect {
    f.area().centered(
        Constraint::Length(width.min(f.area().width)),
        Constraint::Length(height.min(f.area().height)),
    )
}

/// Draws an empty dialog and returns the area inside.
fn frame(f: &mut Frame, title: &str, colour: Color, width: u16, height: u16) -> Rect {
    let area = dialog_area(f, width, height + 2);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(colour))
        .title_top(Line::from(format!(" {title} ")).bold().centered())
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    f.render_widget(Clear, area);
    f.render_widget(block, area);
    inner
}

/// Whether the screen has room for a dialog of this height with `spaces` empty lines added.
fn has_room(f: &Frame, height: u16, spaces: u16) -> bool {
    height + spaces + 2 <= f.area().height
}

/// Draws a text field of a dialog, on a background of its own.
fn draw_field(f: &mut Frame, input: &TextInput, place: Rect, focused: bool, cursor: Cursor) {
    f.render_widget(Block::new().style(FIELD), place);
    // With a margin on both sides.
    let text = part(place, 1, place.width.saturating_sub(2));
    let cursor = if focused { cursor } else { Cursor::Hidden };
    draw_text_input(f, input, text, FIELD, cursor);
    if focused && input.is_fresh() {
        // Only the text, so that it looks selected. The cursor is after it.
        let width = (input.text().width() as u16).min(text.width.saturating_sub(1));
        f.buffer_mut().set_style(part(text, 0, width), CURSOR);
    }
}

fn dialog_width(f: &Frame) -> u16 {
    (f.area().width * 3 / 4).clamp(40, 90)
}

/// Draws the keys of a list in a dialog, like the F-keys in the bottom line. Returns where each one
/// can be clicked.
fn draw_hints(f: &mut Frame, hints: &[(&str, KeyCode)], area: Rect) -> Vec<(Rect, KeyEvent)> {
    let mut x = 0;
    let mut buttons = Vec::new();
    for (text, key) in hints {
        let (name, label) = text.split_once(' ').unwrap_or((text, ""));
        let line = Line::from(vec![Span::from(name).fg(ACCENT).bold(), format!(" {label}").into()]);
        let place = part(area, x, line.width() as u16);
        x += line.width() as u16 + 2;
        f.render_widget(line, place);
        buttons.push((place, (*key).into()));
    }
    buttons
}

/// A button of a dialog.
struct ButtonView {
    label: String,
    /// The key that presses it from anywhere in the dialog, or nothing.
    shortcut: String,
    focused: bool,
    /// What clicking it sends.
    click: KeyEvent,
}

const BUTTON: Style = Style::new().fg(Color::White).bg(Color::DarkGray);
const BUTTON_GAP: u16 = 2;
/// Behind a text field. The same grey as [`BUTTON`] in the terminal's own colours, but `paint`
/// tells them apart, so that with a theme a field is less prominent than a button.
const FIELD: Style = Style::new().fg(Color::White).bg(Color::Indexed(8));
/// What an empty field means. `paint` keeps it readable.
const PLACEHOLDER: Style = Style::new().fg(Color::Gray).bg(Color::Indexed(8));

impl ButtonView {
    fn new(label: &str, shortcut: &str, focused: bool, click: KeyCode) -> ButtonView {
        let (label, shortcut) = (label.into(), shortcut.into());
        ButtonView { label, shortcut, focused, click: click.into() }
    }

    fn text(&self, shortcut: bool) -> String {
        match shortcut && !self.shortcut.is_empty() {
            true => format!(" {} [{}] ", self.label, self.shortcut),
            false => format!(" {} ", self.label),
        }
    }
}

/// The width of buttons beside each other.
fn buttons_width(buttons: &[ButtonView], shortcuts: bool) -> u16 {
    let width = |b: &ButtonView| b.text(shortcuts).width() as u16 + BUTTON_GAP;
    buttons.iter().map(width).sum::<u16>().saturating_sub(BUTTON_GAP)
}

/// Draws a row of buttons in the middle of a line. Returns where each one can be clicked.
fn draw_buttons(
    f: &mut Frame,
    buttons: &[ButtonView],
    danger: bool,
    line: Rect,
) -> Vec<(Rect, KeyEvent)> {
    let shortcuts = buttons_width(buttons, true) <= line.width;
    let mut x = line.width.saturating_sub(buttons_width(buttons, shortcuts)) / 2;
    let mut places = Vec::new();
    for button in buttons {
        let style = match (button.focused, danger) {
            (true, true) => Style::new().fg(Color::White).bg(Color::Red).bold(),
            (true, false) => CURSOR,
            (false, _) => BUTTON,
        };
        let text = button.text(shortcuts);
        let place = part(line, x, text.width() as u16);
        x += text.width() as u16 + BUTTON_GAP;
        f.render_widget(Span::styled(text, style), place);
        places.push((place, button.click));
    }
    places
}

/// Draws OK and Cancel. `focused` is the one with the focus.
fn draw_ok_cancel(f: &mut Frame, focused: Option<Pressed>, line: Rect) -> Vec<(Rect, KeyEvent)> {
    let button = |label, shortcut, button: Pressed| {
        ButtonView::new(label, shortcut, focused == Some(button), button.click_key())
    };
    let buttons = [button("OK", "Enter", Pressed::Ok), button("Cancel", "Esc", Pressed::Cancel)];
    draw_buttons(f, &buttons, false, line)
}

/// Draws the only button of a dialog that waits for something.
fn draw_cancel(f: &mut Frame, line: Rect) -> Vec<(Rect, KeyEvent)> {
    draw_buttons(f, &[ButtonView::new("Cancel", "Esc", true, KeyCode::Esc)], false, line)
}

fn pressed(focus: InputFocus) -> Option<Pressed> {
    match focus {
        InputFocus::Ok => Some(Pressed::Ok),
        InputFocus::Cancel => Some(Pressed::Cancel),
        _ => None,
    }
}

/// The part of a line that starts at `x` and is `width` wide, as far as it fits.
pub fn part(line: Rect, x: u16, width: u16) -> Rect {
    let x = x.min(line.width);
    Rect { x: line.x + x, width: width.min(line.width - x), ..line }
}

/// Returns where the dialog can be clicked.
fn draw_input(f: &mut Frame, d: &InputDialog, cursor: Cursor) -> Vec<(Rect, KeyEvent)> {
    let mask = match d.purpose {
        Purpose::Mask { mode, folders } => Some((mode, folders)),
        _ => None,
    };
    let extra = if mask.is_some() { 1 } else { 0 };
    let (height, spaces) = (4 + 2 * extra, 2 + extra);
    let space = u16::from(has_room(f, height, spaces));
    let inner = frame(f, &d.title, ACCENT, dialog_width(f), height + space * spaces);
    let [_, label, field, _, mode_line, folder_line, _, button_line] =
        Layout::vertical([space, 1, 1, space * extra, extra, extra, 1, 1].map(Constraint::Length))
            .areas(inner);
    f.render_widget(Line::from(shorten(&d.label, label.width as usize)), label);
    let focused = d.focus == InputFocus::Field;
    match d.purpose {
        Purpose::Password { .. } | Purpose::JobPassword(_) => {
            draw_field(f, &d.input.masked(), field, focused, cursor)
        }
        _ => draw_field(f, &d.input, field, focused, cursor),
    }
    let mut buttons = draw_ok_cancel(f, pressed(d.focus), button_line);
    if let Some((mode, folders)) = mask {
        let name = match mode {
            MaskMode::Select => "Select",
            MaskMode::Deselect => "Deselect",
            MaskMode::Invert => "Invert",
        };
        let style = |focus| if d.focus == focus { CURSOR } else { Style::new() };
        let value = Span::styled(format!("< {name} >"), style(InputFocus::Mode));
        let line = Line::from(vec!["Mode: ".into(), value]);
        let place = part(mode_line, 0, line.width() as u16);
        f.render_widget(line, place);
        buttons.push((place, InputDialog::mode_key().into()));
        let text = format!("[{}] Include folders", if folders { 'x' } else { ' ' });
        let place = draw_option(f, "", text, style(InputFocus::Folders), "Ctrl+F", folder_line);
        buttons.push((place, KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)));
    }
    buttons
}

/// Draws a choice and the key that changes it from anywhere in the dialog. Returns its place.
fn draw_option(
    f: &mut Frame,
    label: &'static str,
    value: String,
    style: Style,
    key: &str,
    line: Rect,
) -> Rect {
    let hint = Span::from(format!("  {key}")).style(DIM);
    let text = Line::from(vec![label.into(), Span::styled(value, style), hint]);
    let place = part(line, 0, text.width() as u16);
    f.render_widget(text, place);
    place
}

/// Returns where the dialog can be clicked.
fn draw_transfer(f: &mut Frame, d: &TransferDialog, cursor: Cursor) -> Vec<(Rect, KeyEvent)> {
    // Lines, and empty ones between the groups if the screen has room for them.
    let (mut height, mut spaces) = (5, 3);
    if d.zip {
        height += 2;
        spaces += 2;
    }
    if d.encrypts() {
        height += 3;
        spaces += 1;
    }
    if d.problem.is_some() {
        spaces += 2;
    }
    let spaced = has_room(f, height, spaces);
    let height = if spaced { height + spaces } else { height };
    let inner = frame(f, d.title(), ACCENT, dialog_width(f), height);
    let mut lines = inner.rows();
    let mut line = |space: bool| {
        if space && spaced {
            lines.next();
        }
        lines.next().unwrap_or_default()
    };
    let place = line(true);
    f.render_widget(Line::from(shorten(&d.label, place.width as usize)), place);
    let field = |f: &mut Frame, label: &str, input: &TextInput, focus, line: Rect| {
        let width = label.width() as u16;
        f.render_widget(label, line);
        draw_field(f, input, part(line, width, line.width), d.focus == focus, cursor);
    };
    field(f, "", &d.target, TransferFocus::Target, line(false));

    let mut buttons = Vec::new();
    // A choice, and the key that changes it from anywhere in the dialog.
    let mut option =
        |f: &mut Frame, label: &'static str, value: String, focus, letter: char, line| {
            let style = if d.focus == focus { CURSOR } else { Style::new() };
            let key = format!("Ctrl+{}", letter.to_ascii_uppercase());
            let place = draw_option(f, label, value, style, &key, line);
            buttons.push((place, KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL)));
        };
    let mark = if d.zip { 'x' } else { ' ' };
    option(f, "", format!("[{mark}] Create a ZIP file"), TransferFocus::Zip, 't', line(true));
    if d.zip {
        field(
            f,
            "Password (optional): ",
            &d.password.masked(),
            TransferFocus::Password,
            line(true),
        );
        field(f, "Repeat password:     ", &d.repeat.masked(), TransferFocus::Repeat, line(true));
    }
    if d.encrypts() {
        let (name, notes) = match d.encryption {
            Encryption::Aes256 => (
                "AES-256",
                [
                    "Some apps can't open it, such as macOS's unzip.",
                    "File names and links stay visible without the password.",
                ],
            ),
            Encryption::Legacy => (
                "Legacy",
                [
                    "Opens in almost any app, but is easy to crack.",
                    "File names stay visible without the password.",
                ],
            ),
        };
        option(
            f,
            "Encryption: ",
            format!("< {name} >"),
            TransferFocus::Encryption,
            'e',
            line(true),
        );
        for note in notes {
            f.render_widget(Span::from(note).style(DIM), line(false));
        }
    }
    let mut gap = line(false);
    if let Some(problem) = &d.problem {
        if spaced {
            (gap, _) = (line(false), line(false));
        }
        f.render_widget(Span::from(problem.as_str()).fg(Color::Red).bold(), gap);
    }
    let focused = match d.focus {
        TransferFocus::Ok => Some(Pressed::Ok),
        TransferFocus::Cancel => Some(Pressed::Cancel),
        _ => None,
    };
    buttons.extend(draw_ok_cancel(f, focused, line(false)));
    buttons
}

/// Returns where the dialog can be clicked.
fn draw_link(f: &mut Frame, d: &LinkDialog, cursor: Cursor) -> Vec<(Rect, KeyEvent)> {
    let problem = u16::from(d.problem.is_some());
    let (height, spaces) = (5 + problem, 3 + problem);
    let space = u16::from(has_room(f, height, spaces));
    let inner = frame(f, "Create link", ACCENT, dialog_width(f), height + space * spaces);
    let [_, label, field, _, path_line, _, problem_line, _, button_line] = Layout::vertical(
        [space, 1, 1, space, 1, space * problem, problem, 1, 1].map(Constraint::Length),
    )
    .areas(inner);
    f.render_widget(Line::from(shorten(&d.label, label.width as usize)), label);
    draw_field(f, &d.place, field, d.focus == LinkFocus::Place, cursor);
    let style = if d.focus == LinkFocus::Path { CURSOR } else { Style::new() };
    let value = format!("< {} >", if d.relative { "Relative" } else { "Full" });
    let place = draw_option(f, "Path: ", value, style, "Ctrl+T", path_line);
    if let Some(problem) = &d.problem {
        f.render_widget(Span::from(problem.as_str()).fg(Color::Red).bold(), problem_line);
    }
    let focused = match d.focus {
        LinkFocus::Ok => Some(Pressed::Ok),
        LinkFocus::Cancel => Some(Pressed::Cancel),
        _ => None,
    };
    let mut buttons = draw_ok_cancel(f, focused, button_line);
    buttons.push((place, KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)));
    buttons
}

/// Returns where each button can be clicked.
fn draw_choice(f: &mut Frame, c: &Choice) -> Vec<(Rect, KeyEvent)> {
    let longest = c.buttons.iter().map(|b| b.label.width() as u16 + 10).max().unwrap_or(0);
    let width = if c.vertical { longest.max(50) } else { dialog_width(f) };
    let text = Paragraph::new(c.lines.join("\n")).wrap(Wrap { trim: false });
    let buttons = c.buttons.iter().enumerate().map(|(i, b)| {
        let shortcut = b.hotkey.to_ascii_uppercase().to_string();
        ButtonView::new(&b.label, &shortcut, i == c.focus, KeyCode::Char(b.hotkey))
    });
    // Buttons that don't fit on one row continue on the next.
    let mut rows: Vec<Vec<ButtonView>> = vec![Vec::new()];
    let room = width.min(f.area().width).saturating_sub(4) as usize;
    for (i, b) in buttons.enumerate() {
        let width = b.text(true).width() + BUTTON_GAP as usize;
        let full = rows.last().is_some_and(|r| buttons_width(r, true) as usize + width > room);
        if i > 0 && (c.vertical || full) {
            rows.push(Vec::new());
        }
        if let Some(row) = rows.last_mut() {
            row.push(b);
        }
    }
    let text_height = if c.lines.is_empty() { 0 } else { text.line_count(room as u16) as u16 };
    let gap = text_height.min(1);
    let mut height = text_height + gap + rows.len() as u16;
    // Around the text and between rows of buttons. A menu stays compact.
    let spaces = 1 + rows.len() as u16;
    let space = u16::from(!c.vertical && has_room(f, height, spaces));
    height += space * spaces;
    let button_height = rows.len() as u16 + space * (rows.len() as u16).saturating_sub(1);
    let colour = if c.danger { Color::Red } else { ACCENT };
    let inner = frame(f, &c.title, colour, width, height);
    // On a tiny screen, the buttons matter more than the text.
    let [_, text_area, _, button_area, _] = Layout::vertical([
        Constraint::Length(space),
        Constraint::Fill(1),
        Constraint::Length(gap),
        Constraint::Length(button_height),
        Constraint::Length(space),
    ])
    .areas(inner);
    f.render_widget(text, text_area);
    let mut places = Vec::new();
    // A menu longer than the screen scrolls to its focus.
    let focus = if c.vertical { c.focus + 1 } else { 0 };
    let skip = focus.saturating_sub(button_area.height as usize);
    for (row, line) in
        rows.into_iter().skip(skip).zip(button_area.rows().step_by(1 + space as usize))
    {
        if !c.vertical {
            places.extend(draw_buttons(f, &row, c.danger, line));
            continue;
        }
        // A menu, not buttons.
        for item in row {
            let style = if item.focused { CURSOR } else { Style::new() };
            let text = item.text(true);
            let place = part(line, 0, text.width() as u16);
            f.render_widget(Span::styled(text, style), place);
            places.push((place, item.click));
        }
    }
    places
}

/// Returns where the dialog can be clicked.
fn draw_settings(f: &mut Frame, s: &Settings, theme: Option<&Theme>) -> Vec<(Rect, KeyEvent)> {
    const NAME: usize = 24;
    let space = u16::from(has_room(f, 4, 3));
    let inner = frame(f, "Settings", ACCENT, 50, 4 + 3 * space);
    let [_, setting, _, updates, _, buttons] =
        Layout::vertical([space, 1, space, 1, 1, 1].map(Constraint::Length)).areas(inner);
    let style = |focus| if s.focus == focus { CURSOR } else { Style::new() };
    f.render_widget("Theme", setting);
    let name = theme.map_or(TERMINAL, |t| &t.name);
    let value = format!("{:^NAME$}", fit(name, NAME).trim_end());
    let end = 12 + 3 + NAME as u16;
    f.render_widget(Span::styled(value, style(SettingsFocus::Theme)), part(setting, 15, 24));
    let mut places = Vec::new();
    for (x, arrow, key) in [(12, " ‹ ", '<'), (end, " › ", '>')] {
        let place = part(setting, x, 3);
        f.render_widget(Span::from(arrow).fg(ACCENT).bold(), place);
        places.push((place, KeyCode::Char(key).into()));
    }
    let mark = if s.check_for_updates { 'x' } else { ' ' };
    let text = format!("[{mark}] Check for new versions");
    let place = part(updates, 0, text.width() as u16);
    f.render_widget(Span::styled(text, style(SettingsFocus::Updates)), place);
    places.push((place, KeyCode::Char('n').into()));
    let labels =
        [("Save", "S", SettingsFocus::Save, 's'), ("Cancel", "C", SettingsFocus::Cancel, 'c')];
    let views = labels.map(|(label, shortcut, focus, key)| {
        ButtonView::new(label, shortcut, s.focus == focus, KeyCode::Char(key))
    });
    places.extend(draw_buttons(f, &views, false, buttons));
    places
}

/// Returns where the dialog can be clicked.
fn draw_places(f: &mut Frame, p: &Places) -> Vec<(Rect, KeyEvent)> {
    const NAME: usize = 24;
    let favorites = p.favorites.iter().map(|x| (&x.name, display(x.path.as_ref())));
    let volumes = p.volumes.iter().map(|v| {
        let space =
            v.space.map(|(free, total)| format!("{:>6} free of {:>6}", size(free), size(total)));
        (&v.name, space.unwrap_or_default())
    });
    let mut lines: Vec<MenuLine> = Vec::new();
    for (row, (name, detail)) in favorites.chain(volumes).enumerate() {
        if row == p.favorites.len() {
            lines.push(MenuLine::Rule("Volumes"));
        } else if row == 0 {
            lines.push(MenuLine::Rule("Favorites"));
        }
        let text = format!("{}  {detail}", fit(&display(name.as_ref()), NAME));
        lines.push(MenuLine::Row(row, p.hotkey(row).unwrap_or(' '), text));
    }
    lines.push(MenuLine::Rule(""));
    lines.push(MenuLine::Row(p.servers_row(), '0', "SFTP servers…".into()));
    let side = ["left", "right"][p.panel];
    let title = format!("Places for the {side} panel");
    let mut keys = vec![("+ Add this folder", KeyCode::Char('+'))];
    if p.focus < p.favorites.len() {
        keys.extend([("F6 Rename", KeyCode::F(6)), ("F8 Remove", KeyCode::F(8))]);
    }
    draw_menu(f, &title, &p.problems, lines, p.focus, &keys)
}

/// Returns where the dialog can be clicked.
fn draw_servers(f: &mut Frame, s: &Servers) -> Vec<(Rect, KeyEvent)> {
    const NAME: usize = 24;
    const DETAIL: usize = 32;
    let mut lines: Vec<MenuLine> = Vec::new();
    for (i, row) in s.rows.iter().enumerate() {
        let heading = match row.group {
            Group::SshConfig => "From ~/.ssh/config",
            Group::Saved => "Saved in tfm",
            Group::Connected => "Connected",
        };
        if i == 0 || s.rows[i - 1].group != row.group {
            lines.push(MenuLine::Rule(heading));
        }
        let name = fit(&display(row.title().as_ref()), NAME);
        let detail = fit(&display(row.detail.as_ref()), DETAIL);
        let mark = if row.connected { '●' } else { ' ' };
        let key = Servers::hotkey(i).unwrap_or(' ');
        lines.push(MenuLine::Row(i, key, format!("{name}  {detail} {mark}")));
    }
    if lines.is_empty() {
        lines.push(MenuLine::Note("There are no servers yet."));
    }
    let mut keys = vec![("+ New", KeyCode::Char('+'))];
    if let Some(row) = s.rows.get(s.focus) {
        let (edit, remove) = match row.group {
            Group::Connected => ("F4 Save in tfm", "F8 Forget"),
            _ => ("F4 Edit", "F8 Remove"),
        };
        keys.extend([(edit, KeyCode::F(4)), (remove, KeyCode::F(8))]);
        if row.connected {
            keys.push(("- Disconnect", KeyCode::Char('-')));
        }
    }
    draw_menu(f, "SFTP servers", &s.problems, lines, s.focus, &keys)
}

/// Returns where the dialog can be clicked.
fn draw_server_form(f: &mut Frame, form: &ServerForm, cursor: Cursor) -> Vec<(Rect, KeyEvent)> {
    const LABEL: u16 = 14;
    let new = form.before.is_none();
    let height = TEXT_FIELDS.len() as u16 + 3 + u16::from(!new);
    // Before each field and the checkbox, and at the end.
    let spaces = TEXT_FIELDS.len() as u16 + 1 + u16::from(!new);
    let spaced = has_room(f, height, spaces);
    let height = if spaced { height + spaces } else { height };
    let title = match form.unsaved {
        true => "Save server",
        false if new => "New server",
        false => "Edit server",
    };
    let inner = frame(f, title, ACCENT, 70, height);
    let mut lines = inner.rows();
    let mut line = |space: bool| {
        if space && spaced {
            lines.next();
        }
        lines.next().unwrap_or_default()
    };
    let mut places = Vec::new();
    for field in TEXT_FIELDS {
        let (label, empty) = match field {
            Field::Name => ("Name", "the same as the host"),
            Field::Host => ("Host", "name or address"),
            Field::Port => ("Port", "from ~/.ssh/config, or 22"),
            Field::User => ("User", "from ~/.ssh/config"),
            Field::Key => ("Key file", "from ~/.ssh/config"),
            _ => ("Start folder", "your home folder on the server"),
        };
        let row = line(true);
        f.render_widget(label, row);
        let value = part(row, LABEL, row.width);
        let input = form.text(field);
        if !form.fields().contains(&field) {
            let text = format!("{}  (~/.ssh/config)", display(input.text().as_ref()));
            f.render_widget(Span::from(text).style(DIM), part(value, 1, value.width));
            continue;
        }
        let focused = form.focus == field;
        draw_field(f, input, value, focused, cursor);
        if input.is_empty() {
            // After the cursor, so that it doesn't look like something typed.
            let place = part(value, 3, value.width.saturating_sub(4));
            f.render_widget(Span::from(empty).style(PLACEHOLDER), place);
        }
        places.push((row, form.click_key(field).into()));
    }
    let style = |field| if form.focus == field { CURSOR } else { Style::new() };
    if !new {
        let mark = if form.forget { 'x' } else { ' ' };
        let text = format!("[{mark}] Forget the saved password and passphrase");
        let place = part(line(true), 0, text.width() as u16);
        f.render_widget(Span::styled(text, style(Field::Forget)), place);
        places.push((place, form.click_key(Field::Forget).into()));
    }
    let gap = line(false);
    if let Some(problem) = &form.problem {
        f.render_widget(Span::from(problem.as_str()).fg(Color::Red).bold(), gap);
    }
    let _ = line(false);
    let row = line(false);
    let button = |label, shortcut, field| {
        ButtonView::new(label, shortcut, form.focus == field, form.click_key(field))
    };
    let mut buttons =
        vec![button("Save", "Enter", Field::Save), button("Cancel", "Esc", Field::Cancel)];
    if new {
        buttons.insert(0, button("Connect", "", Field::Connect));
    }
    places.extend(draw_buttons(f, &buttons, false, row));
    places
}

enum MenuLine {
    /// Something to choose, with its number and key.
    Row(usize, char, String),
    /// A line across the menu before a group, with the group's title if it has one.
    Rule(&'static str),
    Note(&'static str),
}

/// Draws a line across a frame, from border to border, with a title if it has one.
pub fn draw_rule(f: &mut Frame, whole: Rect, title: &str, style: Style) {
    let rule = format!("├{}┤", "─".repeat(whole.width.saturating_sub(2) as usize));
    f.render_widget(Span::styled(rule, style), whole);
    if !title.is_empty() {
        let title = format!(" {title} ");
        let place = part(whole, 2, title.width() as u16);
        f.render_widget(Span::from(title).bold(), place);
    }
}

/// Returns where the menu can be clicked.
fn draw_menu(
    f: &mut Frame,
    title: &str,
    problems: &[String],
    lines: Vec<MenuLine>,
    focus: usize,
    keys: &[(&str, KeyCode)],
) -> Vec<(Rect, KeyEvent)> {
    const WIDTH: u16 = 70;
    let text = Paragraph::new(problems.join("\n")).fg(Color::Red).wrap(Wrap { trim: false });
    let room = WIDTH.min(f.area().width).saturating_sub(4);
    let problem_height = if problems.is_empty() { 0 } else { text.line_count(room) as u16 };
    let inner = frame(f, title, ACCENT, WIDTH, problem_height + lines.len() as u16 + 2);
    let [problem_area, list, _, hint] = Layout::vertical([
        Constraint::Length(problem_height),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    f.render_widget(text, problem_area);
    // A menu longer than the screen scrolls to its focus.
    let is_focus = |line: &MenuLine| matches!(line, MenuLine::Row(row, ..) if *row == focus);
    let skip =
        (lines.iter().position(is_focus).unwrap_or(0) + 1).saturating_sub(list.height as usize);
    let mut places = Vec::new();
    for (item, line) in lines.into_iter().skip(skip).zip(list.rows()) {
        let (row, key, text) = match item {
            MenuLine::Row(row, key, text) => (row, key, text),
            MenuLine::Rule(title) => {
                // Over the padding, to meet the border on both sides.
                let whole = Rect { x: line.x.saturating_sub(2), width: line.width + 4, ..line };
                draw_rule(f, whole.intersection(f.area()), title, Style::new().fg(ACCENT));
                continue;
            }
            MenuLine::Note(text) => {
                f.render_widget(text, line);
                continue;
            }
        };
        let text = format!("  {}  {text}", key.to_ascii_uppercase());
        let style = if row == focus { CURSOR } else { Style::new() };
        f.render_widget(Span::styled(fit(&text, line.width as usize), style), line);
        places.push((line, click_key(row).into()));
    }
    places.extend(draw_hints(f, keys, hint));
    places
}

/// Returns where the dialog can be clicked.
fn draw_palette(f: &mut Frame, p: &mut Palette, cursor: Cursor) -> Vec<(Rect, KeyEvent)> {
    const MAIN: usize = 16;
    const SECOND: usize = 11;
    // The size for all commands, so that the dialog doesn't jump while typing.
    let inner = frame(f, "Palette", ACCENT, 64, Palette::all().count() as u16 + 4);
    let [field, _, list, _, hint] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    f.render_widget(Span::from("> ").fg(ACCENT).bold(), field);
    draw_field(f, p.input(), part(field, 2, field.width), true, cursor);
    p.page = list.height as usize;
    let matches = p.matches();
    if matches.is_empty() {
        f.render_widget(Span::from("No command has this name").style(DIM), list);
    }
    let skip = (p.focus() + 1).saturating_sub(p.page);
    let name_width = (list.width as usize).saturating_sub(MAIN + SECOND + 3);
    let mut places = Vec::new();
    for ((row, c), line) in matches.iter().enumerate().skip(skip).zip(list.rows()) {
        let key = |key: Option<_>| key.map(key_name).unwrap_or_default();
        let (main, second) = (key(c.main_key), key(c.second_key));
        let text = format!(" {} {main:<MAIN$} {second:<SECOND$}", fit(c.name, name_width));
        let style = if row == p.focus() { CURSOR } else { Style::new() };
        f.render_widget(Span::styled(text, style), line);
        places.push((line, Palette::click_key(row).into()));
    }
    let keys = [("Enter run", KeyCode::Enter), ("Esc close", KeyCode::Esc)];
    places.extend(draw_hints(f, &keys, hint));
    places
}

/// Returns where the dialog can be clicked.
fn draw_opening(f: &mut Frame, archive: &Path) -> Vec<(Rect, KeyEvent)> {
    let space = u16::from(has_room(f, 4, 2));
    let inner = frame(f, "Opening", ACCENT, dialog_width(f), 4 + 2 * space);
    let [_, name, text, _, hint] =
        Layout::vertical([space, 1, 1, 1, 1].map(Constraint::Length)).areas(inner);
    let width = inner.width as usize;
    f.render_widget(Line::from(shorten(&address::show(archive), width)), name);
    f.render_widget(Line::from("Reading the list of files…"), text);
    draw_cancel(f, hint)
}

/// Returns where the dialog can be clicked.
fn draw_checking(f: &mut Frame) -> Vec<(Rect, KeyEvent)> {
    let space = u16::from(has_room(f, 3, 2));
    let inner = frame(f, "Update TFM", ACCENT, dialog_width(f), 3 + 2 * space);
    let [_, text, _, hint] =
        Layout::vertical([space, 1, 1, 1].map(Constraint::Length)).areas(inner);
    f.render_widget(Line::from("Checking for a new version…"), text);
    draw_cancel(f, hint)
}

/// Returns where the dialog can be clicked.
fn draw_connecting(f: &mut Frame, server: &str, connected: bool) -> Vec<(Rect, KeyEvent)> {
    let space = u16::from(has_room(f, 4, 2));
    let inner = frame(f, "Server", ACCENT, dialog_width(f), 4 + 2 * space);
    let [_, name, text, _, hint] =
        Layout::vertical([space, 1, 1, 1, 1].map(Constraint::Length)).areas(inner);
    f.render_widget(Line::from(shorten(&display(server.as_ref()), inner.width as usize)), name);
    f.render_widget(
        Line::from(if connected { "Reading the folder…" } else { "Connecting…" }),
        text,
    );
    draw_cancel(f, hint)
}

/// Returns where the dialog can be clicked.
fn draw_secret(f: &mut Frame, d: &SecretDialog, cursor: Cursor) -> Vec<(Rect, KeyEvent)> {
    let text = Paragraph::new(d.lines.join("\n")).wrap(Wrap { trim: false });
    let width = dialog_width(f);
    let lines = text.line_count(width.saturating_sub(4)) as u16;
    let extra = u16::from(d.save.is_some());
    let (height, spaces) = (lines + 3 + extra, 2 + extra);
    let space = u16::from(has_room(f, height, spaces));
    let inner = frame(f, &d.title, ACCENT, width, height + space * spaces);
    // On a tiny screen, the field matters more than the text.
    let [_, label, field, _, option, _, hint, _] = Layout::vertical([
        Constraint::Length(space),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(space * extra),
        Constraint::Length(extra),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(space),
    ])
    .areas(inner);
    f.render_widget(text, label);
    draw_field(f, &d.input.masked(), field, d.focus == InputFocus::Field, cursor);
    let mut buttons = draw_ok_cancel(f, pressed(d.focus), hint);
    if let Some(save) = d.save {
        let checkbox = format!("[{}] Save in {STORE_NAME}", if save { 'x' } else { ' ' });
        let style = if d.focus == InputFocus::Save { CURSOR } else { Style::new() };
        let place = draw_option(f, "", checkbox, style, "Ctrl+S", option);
        buttons.push((place, KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)));
    }
    buttons
}

fn draw_progress(
    f: &mut Frame,
    r: &RunningJob,
    jobs: usize,
    focus: ProgressFocus,
) -> Vec<(Rect, KeyEvent)> {
    let p = r.job.progress();
    let unpacking = r.unpacked.is_some();
    let title = if unpacking { "Unpacking" } else { title(r.job.kind) };
    let space = u16::from(has_room(f, 5, 2));
    let inner = frame(f, title, ACCENT, dialog_width(f), 5 + 2 * space);
    let [_, name, gauge, numbers, _, hint] =
        Layout::vertical([space, 1, 1, 1, 1, 1].map(Constraint::Length)).areas(inner);
    let width = inner.width as usize;
    f.render_widget(Line::from(shorten(&address::show(&p.current), width)), name);
    let percent = percent(r).unwrap_or(0);
    f.render_widget(
        Gauge::default().percent(percent).gauge_style(Style::new().fg(ACCENT).bg(Color::DarkGray)),
        gauge,
    );
    let text = if r.cancelling {
        "Cancelling…".into()
    } else if p.counting {
        format!("Counting: {} items, {}", group(p.items_total), size(p.bytes_total))
    } else if matches!(r.job.kind, OpKind::Copy | OpKind::Move) {
        format!(
            "{} of {} · {} of {} items",
            size(p.bytes_done),
            size(p.bytes_total),
            group(p.items_done),
            group(p.items_total)
        )
    } else {
        format!("{} of {} items", group(p.items_done), group(p.items_total))
    };
    f.render_widget(Line::from(text), numbers);
    let shown = ProgressFocus::buttons(unpacking, jobs);
    let focus = focus.among(shown);
    let buttons: Vec<ButtonView> = shown
        .iter()
        .map(|&button| {
            let (label, shortcut, key) = match button {
                ProgressFocus::Background => ("Background", "B", 'b'),
                ProgressFocus::Next => ("Next operation", "N", 'n'),
                ProgressFocus::Cancel => ("Cancel", "C", 'c'),
            };
            ButtonView::new(label, shortcut, button == focus, KeyCode::Char(key))
        })
        .collect();
    draw_buttons(f, &buttons, false, hint)
}

// --- Viewer ---

/// A row from column `left` on: the search match, and the syntax highlighting elsewhere.
fn viewer_line(row: &Row, left: usize) -> Line<'static> {
    let found = Style::new().fg(Color::Black).bg(Color::Yellow);
    let mut spans: Vec<Span> = Vec::new();
    let mut styles = row.styles.iter().peekable();
    let mut syntax = Style::new();
    for (i, c) in row.text.chars().enumerate() {
        while let Some((_, s)) = styles.next_if(|(from, _)| *from <= i) {
            syntax = syntax_style(*s);
        }
        if i < left {
            continue;
        }
        let in_match = row.highlight.is_some_and(|(from, to)| (from..to).contains(&i));
        let style = if in_match { found } else { syntax };
        match spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push(c),
            _ => spans.push(Span::styled(c.to_string(), style)),
        }
    }
    Line::from(spans)
}

/// Shows the keys for the other matches after the first `used` columns, like the F-keys: with both
/// keys, or only the letters, if there is room. Returns where they can be clicked.
fn draw_search_keys(f: &mut Frame, area: Rect, used: usize) -> Vec<(Rect, KeyEvent)> {
    let room = (area.width as usize).saturating_sub(used);
    let variants = [["Shift+F7/n", "Alt+F7/N"], ["n", "N"]].map(|[next, previous]| {
        [(next, "Next", 'n'), (previous, "Previous", 'N')].map(|(name, label, key)| {
            let name = Span::from(format!(" {name} ")).fg(ACCENT).bold();
            (Line::from(vec![name, label.into(), " ".into()]), KeyCode::Char(key).into())
        })
    });
    let fits =
        |keys: &[(Line, KeyEvent); 2]| keys.iter().map(|k| k.0.width()).sum::<usize>() <= room;
    let mut x = area.x + used as u16;
    let mut buttons = Vec::new();
    for (line, key) in variants.into_iter().find(fits).into_iter().flatten() {
        let place = Rect { x, width: line.width() as u16, ..area };
        f.render_widget(line, place);
        buttons.push((place, key));
        x += place.width;
    }
    buttons
}

/// Returns the parts of the screen, for the theme.
fn draw_viewer(f: &mut Frame, app: &mut App) -> Vec<(Rect, Part)> {
    let [header, body, footer] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(1), Constraint::Length(1)])
            .areas(f.area());
    app.view_size = (body.width as usize, body.height as usize);
    app.buttons.clear();
    let Some(state) = app.viewer.as_mut() else { return Vec::new() };
    let rendered = state.is_rendered(app.rendered);
    let can_render = state.rendering.is_some();
    let document = state.rendering.as_ref().and_then(|r| r.document());
    let drawing = state.drawing(app.rendered, &app.images);
    let drawn = drawing.is_some();
    let can_draw = app.images.supported() && state.drawing.is_some();
    state.room = Size::new(body.width, body.height);
    let v = &mut state.viewer;
    let (rows, top) = if rendered {
        if let Some(document) = &document {
            state.page.update(document, body.width as usize, body.height as usize);
        }
        (state.page.visible(body.height as usize), state.page.offset())
    } else if drawn {
        (Vec::new(), 0)
    } else {
        (v.rows(body.width as usize, body.height as usize), v.top())
    };

    let mode = match (v.hex, v.wrap) {
        _ if matches!(drawing, Some(Drawing::Pending)) => "drawing…",
        _ if drawn => RENDERED,
        _ if rendered && document.is_none() => "rendering…",
        _ if rendered => RENDERED,
        (true, _) => "hex",
        (false, true) => "wrap",
        (false, false) => "no wrap",
    };
    let percent = (top * 100).checked_div(v.size()).unwrap_or(100);
    let right = match drawing {
        Some(Drawing::Ready { width, height, .. }) => {
            format!(" {mode} · {width} × {height} · {} ", size(v.size()))
        }
        _ => format!(" {mode} · {} · {percent}% ", size(v.size())),
    };
    let room = (header.width as usize).saturating_sub(right.width() + 1);
    let left = fit(&address::show(&state.path), room);
    f.render_widget(Line::from(format!(" {left}{right}")).style(CURSOR), header);

    let left = if v.wrap || v.hex || rendered { 0 } else { v.left };
    let lines = rows.into_iter().map(|row| viewer_line(&row, left));
    f.render_widget(Text::from_iter(lines), body);
    if let Some((protocol, place)) = app.images.visible(body).filter(|_| drawn) {
        f.render_widget(ratatui_image::Image::new(protocol), place);
    }

    let bottom = if let Some(n) = &state.notice {
        let line = Line::from(format!(" {n} ")).fg(ACCENT);
        let used = line.width();
        f.render_widget(line, footer);
        if state.has_match {
            app.buttons = draw_search_keys(f, footer, used);
        }
        Part::Command
    } else {
        let mut labels = vec![(2, "Wrap"), (4, "Hex"), (7, "Search"), (10, "Close")];
        if drawn {
            labels.retain(|(key, _)| *key != 7);
        }
        if can_render || can_draw {
            labels.insert(2, (5, if rendered || drawn { "Source" } else { "Rendered" }));
        }
        if rendered || drawn {
            labels.remove(0);
        }
        let labels: Vec<KeyLabel> = labels.iter().map(plain_key).collect();
        app.buttons = draw_keys(f, &labels, footer);
        if state.has_match && !drawn {
            let used = app.buttons.iter().map(|(place, _)| place.width as usize).sum();
            app.buttons.extend(draw_search_keys(f, footer, used));
        }
        Part::Keys
    };
    vec![(header, Part::Main), (body, Part::Main), (footer, bottom)]
}
