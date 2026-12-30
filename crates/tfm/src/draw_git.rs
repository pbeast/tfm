//! Draws what `git` knows.

use crate::draw::{ACCENT, DIM};
use crate::format::shorten;
use ratatui::style::{Color, Stylize};
use ratatui::text::{Line, Span};
use tfm_core::git::{Head, Status, Upstream};
use unicode_width::UnicodeWidthStr;

/// The branch and what there is to do, in at most `room` columns.
pub fn prompt_line(status: &Status, room: usize) -> Line<'static> {
    let (ahead, behind) = match status.upstream {
        Upstream::At { ahead, behind } => (ahead, behind),
        Upstream::None | Upstream::Gone => (0, 0),
    };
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
