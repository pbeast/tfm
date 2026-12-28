//! Sizes, dates and names as shown to the user.

use chrono::{DateTime, Datelike, Local};
use std::time::SystemTime;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// At most six columns: "999", "1.2 K", "340 M".
pub fn size(bytes: u64) -> String {
    if bytes < 1000 {
        return bytes.to_string();
    }
    let mut value = bytes as f64;
    let mut unit = "";
    for u in ["K", "M", "G", "T", "P", "E"] {
        // Decimal units, as in Finder.
        value /= 1000.0;
        unit = u;
        if value < 999.5 {
            break;
        }
    }
    if value < 9.95 { format!("{value:.1} {unit}") } else { format!("{value:.0} {unit}") }
}

/// Twelve columns: the time for this year, the year for others.
pub fn short_time(time: SystemTime) -> String {
    let t: DateTime<Local> = time.into();
    if t.year() == Local::now().year() {
        t.format("%d %b %H:%M").to_string()
    } else {
        t.format("%d %b  %Y").to_string()
    }
}

pub fn full_time(time: SystemTime) -> String {
    DateTime::<Local>::from(time).format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Shortens in the middle, so that the extension stays visible.
pub fn shorten(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.into();
    }
    let Some(room) = width.checked_sub(1) else {
        return String::new();
    };
    let tail_room = room / 3;
    let take = |chars: &mut dyn Iterator<Item = char>, room: usize| {
        let mut used = 0;
        let mut out = Vec::new();
        for c in chars {
            used += c.width().unwrap_or(0);
            if used > room {
                break;
            }
            out.push(c);
        }
        out
    };
    let tail = take(&mut text.chars().rev(), tail_room);
    let head = take(&mut text.chars(), room - tail_room);
    head.into_iter().chain(['…']).chain(tail.into_iter().rev()).collect()
}

/// Exactly `width` columns, shortened or padded.
pub fn fit(text: &str, width: usize) -> String {
    let mut s = shorten(text, width);
    s.extend(std::iter::repeat_n(' ', width.saturating_sub(s.width())));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        let s: Vec<_> =
            [0, 999, 1000, 9_949, 9_950, 999_499, 999_500, 5_000_000_000].map(size).into();
        assert_eq!(s, ["0", "999", "1.0 K", "9.9 K", "10 K", "999 K", "1.0 M", "5.0 G"]);
    }

    #[test]
    fn shortens_in_the_middle() {
        assert_eq!(shorten("short", 5), "short");
        assert_eq!(shorten("a-long-name.txt", 10), "a-long…txt");
        assert_eq!(fit("日本語日本語", 6).width(), 6);
        assert_eq!(shorten("abc", 0), "");
    }
}
