//! Draws what `git` knows.

use crate::app::App;
use crate::draw::{ACCENT, CURSOR, Cursor, DIM, draw_rule, draw_text_input, part};
use crate::format::{fit, shorten};
use crate::git::{BUTTONS, GitButton, Item, NO_GIT, Row, Target};
use crate::git_tree::Folder;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph, Wrap};
use tfm_core::git::history::{Commit, Label};
use tfm_core::git::pulls::{Checks, PullRequest};
use tfm_core::git::{Change, Changed, Head, Problem, Status, Upstream};
use tfm_core::panel::display;
use unicode_width::UnicodeWidthStr;

/// The colours of the history's lanes.
const LANES: [Color; 6] =
    [Color::Cyan, Color::Magenta, Color::Yellow, Color::Green, Color::Blue, Color::Red];
/// More lanes than this would leave no room for the titles. Each has two columns, but the last.
const MAX_LANES: usize = 8;

/// The branch and what there is to do, in at most `room` columns.
pub fn prompt_line(status: &Status, room: usize) -> Line<'static> {
    let (ahead, behind) = ahead_behind(status);
    let counts = [
        ('↑', ahead, None),
        ('↓', behind, None),
        ('●', status.changed_files(), None),
        ('!', status.conflicts.len(), Some(Color::Red)),
    ];
    let counts: Vec<Span> = counts
        .into_iter()
        .filter(|(_, n, _)| *n > 0)
        .map(|(sign, n, colour)| {
            let text = Span::from(format!(" {sign}{n}"));
            colour.map_or(text.clone().style(DIM), |c| text.fg(c))
        })
        .collect();
    let (Head::Branch(name) | Head::Detached(name)) = &status.head;
    let needed: usize = counts.iter().map(Span::width).sum();
    // A few letters of the branch matter more than the numbers.
    let fits = needed + name.width().min(4) <= room;
    let left = if fits { room - needed } else { room };
    let mut line = Line::from(Span::from(shorten(name, left)).fg(ACCENT));
    if fits {
        line.extend(counts);
    }
    line
}

/// How many commits there are to push and to pull.
fn ahead_behind(status: &Status) -> (usize, usize) {
    match status.upstream {
        Upstream::At { ahead, behind } => (ahead, behind),
        Upstream::None | Upstream::Gone => (0, 0),
    }
}

pub fn draw_git_panel(f: &mut Frame, app: &mut App, area: Rect, cursor: Cursor) {
    let types = app.types_message() && app.dialog.is_none();
    let message = app.git.message().clone();
    let Some(view) = &mut app.git_view else { return };
    let git = &app.git;
    view.area = area;
    view.places.clear();
    let (border, title_style) = if view.focused {
        (Style::new().fg(ACCENT), CURSOR.add_modifier(Modifier::BOLD))
    } else {
        (DIM, Style::new())
    };
    let room = (area.width as usize).saturating_sub(4);
    let title = match git.status() {
        Some(status) => {
            let (Head::Branch(name) | Head::Detached(name)) = &status.head;
            let counts = [('↑', ahead_behind(status).0), ('↓', ahead_behind(status).1)];
            let counts = counts.into_iter().filter(|(_, n)| *n > 0);
            let counts: String = counts.map(|(sign, n)| format!(" {sign}{n}")).collect();
            let failed = if git.fetch_failed() { " · not fetched" } else { "" };
            format!("Git: {name}{counts}{failed}")
        }
        None => "Git".into(),
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .padding(Padding::horizontal(1))
        .title_top(
            Line::from(format!(" {} ", shorten(&title, room))).style(title_style).centered(),
        );
    let inner = block.inner(area);
    f.render_widget(block, area);
    let layout = if git.flat { " list " } else { " tree " };
    // Before the corner, like the sort order of a file panel.
    let x = area.width.saturating_sub(2 + layout.width() as u16);
    let bottom = Rect { y: area.bottom().saturating_sub(1), height: area.height.min(1), ..area };
    let Some(status) = git.status() else {
        let text = match git.problem() {
            Some(Problem::NoGit) => NO_GIT,
            Some(Problem::Failed(text)) => text,
            None if git.is_busy() => "Reading…",
            None => "Not in a Git repository",
        };
        f.render_widget(Paragraph::new(text).style(DIM).wrap(Wrap { trim: false }), inner);
        return;
    };
    let place = part(bottom, x, layout.width() as u16);
    f.render_widget(Span::from(layout).style(DIM), place);
    view.places.push((place, Target::Layout));
    let [message_line, button_line, list] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Fill(1)])
            .areas(inner);

    let label = "Message: ";
    f.render_widget(Span::from(label).bold(), message_line);
    let field = part(message_line, label.width() as u16, message_line.width);
    let show = if types { cursor } else { Cursor::Hidden };
    if !field.is_empty() {
        draw_text_input(f, &message, field, Style::new().underlined(), show);
    }
    view.places.push((message_line, Target::Row(Row::Message)));

    let (ahead, behind) = ahead_behind(status);
    let mut x = 0;
    for button in BUTTONS {
        let (name, sign, n) = match button {
            GitButton::Commit => ("Commit", ' ', 0),
            GitButton::Pull => ("Pull", '↓', behind),
            GitButton::Push => ("Push", '↑', ahead),
        };
        let count = if n > 0 { format!(" {sign}{n}") } else { String::new() };
        let text = format!("[ {name}{count} ]");
        let place = part(button_line, x, text.width() as u16);
        x += text.width() as u16 + 1;
        let on_it = view.focused && view.cursor == Row::Buttons && view.button == button;
        f.render_widget(Span::styled(text, if on_it { CURSOR } else { Style::new() }), place);
        view.places.push((place, Target::Button(button)));
    }

    let items = git.items();
    let height = list.height as usize;
    if let Some(at) = items.iter().position(|i| i.row().as_ref() == Some(&view.cursor)) {
        // Together with the title above the first row.
        view.top = view.top.min(at.saturating_sub(1));
        if height > 0 && at >= view.top + height {
            view.top = at + 1 - height;
        }
    } else {
        view.top = 0;
    }
    view.top = view.top.min(items.len().saturating_sub(height));
    for (item, line) in items.iter().skip(view.top).zip(list.rows()) {
        let on_it = view.focused && item.row().as_ref() == Some(&view.cursor);
        match item {
            Item::Rule(title) => {
                let whole = Rect { x: area.x, width: area.width, ..line };
                draw_rule(f, whole, title, border);
            }
            Item::Note(text) => f.render_widget(Span::from(text.as_str()).style(DIM), line),
            Item::Folder(..) | Item::File(..) | Item::Pull(_) | Item::Commit(_) => {
                let width = line.width as usize;
                let mut text = match item {
                    Item::File(_, file, lines) => file_line(file, lines.as_deref(), width),
                    Item::Folder(_, folder) => folder_line(folder, width),
                    Item::Pull(pull) => pull_line(pull, width),
                    Item::Commit(commit) => commit_line(commit, width),
                    Item::Rule(_) | Item::Note(_) => Line::default(),
                };
                if on_it {
                    text = Line::styled(text.to_string(), CURSOR);
                }
                f.render_widget(text, line);
            }
        }
        view.places.extend(item.row().map(|row| (line, Target::Row(row))));
    }
}

/// The name, and how many files are in it if they aren't shown.
fn folder_line(folder: &Folder, width: usize) -> Line<'static> {
    let sign = if folder.folded { '▸' } else { '▾' };
    let name = display(folder.name.as_os_str());
    // As git writes them.
    let name = if cfg!(windows) { name.replace('\\', "/") } else { name };
    let name = format!("{sign} {name}");
    let count = if folder.folded { format!(" {}", folder.files) } else { String::new() };
    let room = width.saturating_sub(folder.lines.width() + count.width());
    let lines = Span::from(folder.lines.clone()).style(DIM);
    Line::from(vec![lines, fit(&name, room).into(), Span::from(count).style(DIM)])
}

/// The name, where the file is if that isn't clear, and the letter of its change at the right edge.
fn file_line(file: &Changed, lines: Option<&str>, width: usize) -> Line<'static> {
    let name = display(file.path.file_name().unwrap_or(file.path.as_os_str()));
    let folder = file.path.parent().map(|p| display(p.as_os_str())).unwrap_or_default();
    let place = match &file.old_path {
        Some(old) => format!("← {}", display(old.as_os_str())),
        None if lines.is_some() => String::new(),
        None => folder,
    };
    let lines = lines.unwrap_or_default();
    let room = width.saturating_sub(2 + lines.width());
    let name = shorten(&name, room);
    let place = fit(&format!("  {place}"), room - name.width());
    let colour = match file.change {
        Change::Modified => Color::Yellow,
        Change::Added | Change::New => Color::Green,
        Change::Deleted | Change::Conflict => Color::Red,
        Change::Renamed => Color::Cyan,
    };
    let letter = Span::from(format!(" {}", file.change.letter())).fg(colour);
    Line::from(vec![
        Span::from(lines.to_string()).style(DIM),
        name.into(),
        Span::from(place).style(DIM),
        letter,
    ])
}

/// The number and the title, with the state of the checks at the right edge.
fn pull_line(pull: &PullRequest, width: usize) -> Line<'static> {
    let draft = if pull.draft { " draft" } else { "" };
    let (sign, colour) = match pull.checks {
        Checks::None => (' ', Color::Reset),
        Checks::Running => ('●', Color::Yellow),
        Checks::Passed => ('✓', Color::Green),
        Checks::Failed => ('✗', Color::Red),
    };
    let room = width.saturating_sub(2 + draft.width());
    let title = format!("#{} {}", pull.number, display(pull.title.as_ref()));
    Line::from(vec![
        fit(&title, room).into(),
        Span::from(draft).style(DIM),
        Span::from(format!(" {sign}")).fg(colour),
    ])
}

/// The graph, the names that point to the commit, its title, and the author if there is room.
fn commit_line(commit: &Commit, width: usize) -> Line<'static> {
    let graph = commit.graph.iter().take((2 * MAX_LANES - 1).min(width));
    let mut spans: Vec<Span> =
        graph.map(|(c, lane)| Span::from(c.to_string()).fg(LANES[lane % LANES.len()])).collect();
    spans.push(" ".into());
    for label in &commit.labels {
        let (name, style) = match label {
            Label::Head(name) => (name, Style::new().fg(ACCENT).bold()),
            Label::Branch(name) | Label::Remote(name) | Label::Tag(name) => (name, DIM),
        };
        spans.push(Span::styled(format!("[{}] ", shorten(name, width / 3)), style));
    }
    let used: usize = spans.iter().map(Span::width).sum();
    let left = width.saturating_sub(used);
    let title = display(commit.title.as_ref());
    let author = format!("  {}", display(commit.author.as_ref()));
    let fits = title.width() + author.width() <= left;
    let room = if fits { left - author.width() } else { left };
    spans.push(fit(&title, room).into());
    if fits {
        spans.push(Span::from(author).style(DIM));
    }
    Line::from(spans)
}
