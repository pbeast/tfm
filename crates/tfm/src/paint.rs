//! Applies a theme to a finished screen. Everything is drawn with the colours of the terminal's
//! palette, and with a theme they are replaced here, all in one place.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use tfm_core::theme::{Area, Rgb, Theme, contrast, mix, nearest_256};

/// Kitty's protocol shows a picture through this character. Its colour is the picture's number.
const PICTURE: char = '\u{10eeee}';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Main,
    Command,
    Keys,
    Dialog,
}

/// Replaces the colours in one part of the screen. What already has a theme's colours keeps them.
/// `truecolour` is whether the terminal knows more than 256 colours.
pub fn apply(buffer: &mut Buffer, place: Rect, part: Part, theme: &Theme, truecolour: bool) {
    let own = match part {
        Part::Main => &None,
        Part::Command => &theme.command,
        Part::Keys => &theme.keys,
        Part::Dialog => &theme.dialog,
    };
    let area = own.clone().unwrap_or(Area {
        foreground: theme.foreground,
        background: theme.background,
        accent: theme.palette[6],
        accent_background: theme.background,
        dim: theme.palette[8],
    });
    let show = |(r, g, b): Rgb| match truecolour {
        true => Color::Rgb(r, g, b),
        false => Color::Indexed(nearest_256((r, g, b))),
    };
    let from_palette = |c: Color| palette_index(c).map(|i| theme.palette[i]);
    // The grey behind buttons. The palette's own is in the middle between light and dark, where no
    // text is easy to read.
    let raised = mix(area.background, area.foreground, 0.2);
    // The one behind text fields, which `draw` writes in another way.
    let field = mix(area.background, area.foreground, 0.12);
    // What an empty field means: secondary, but readable.
    let placeholder = (8..=20)
        .map(|step| mix(field, area.foreground, f64::from(step) / 20.0))
        .find(|c| contrast(*c, field) >= 3.0)
        .unwrap_or(area.foreground);
    let behind = |c: Color| match c {
        Color::DarkGray => Some(raised),
        Color::Indexed(8) => Some(field),
        c => from_palette(c),
    };
    // The palette is made for the main background, so elsewhere a colour may need its bright or
    // dark counterpart.
    let readable = |i: usize| {
        let fits = |c: &Rgb| own.is_none() || contrast(*c, area.background) >= 3.0;
        [theme.palette[i], theme.palette[i ^ 8]].into_iter().find(fits).unwrap_or(area.foreground)
    };
    for position in place.intersection(buffer.area).positions() {
        let cell = &mut buffer[position];
        let plain = cell.bg == Color::Reset;
        let accent = plain && cell.fg == Color::Cyan;
        if !cell.symbol().contains(PICTURE) {
            let fixed = matches!(cell.fg, Color::Black | Color::White);
            if let (true, Some(background)) = (fixed, behind(cell.bg)) {
                // Black or white was meant to stand out, which depends on the theme.
                cell.fg = show(theme.text_on(background));
            } else if cell.bg == Color::Indexed(8) && cell.fg == Color::Gray {
                cell.fg = show(placeholder);
            } else if accent {
                cell.fg = show(area.accent);
            } else if plain && cell.fg == Color::DarkGray {
                cell.fg = show(area.dim);
            } else if cell.fg == Color::Reset {
                cell.fg = show(area.foreground);
            } else if let (true, Some(i)) = (plain, palette_index(cell.fg)) {
                cell.fg = show(readable(i));
            } else if let Some(colour) = from_palette(cell.fg) {
                cell.fg = show(colour);
            }
        }
        if accent {
            cell.bg = show(area.accent_background);
        } else if plain {
            cell.bg = show(area.background);
        } else if let Some(colour) = behind(cell.bg) {
            cell.bg = show(colour);
        }
    }
}

fn palette_index(colour: Color) -> Option<usize> {
    Some(match colour {
        Color::Black => 0,
        Color::Red => 1,
        Color::Green => 2,
        Color::Yellow => 3,
        Color::Blue => 4,
        Color::Magenta => 5,
        Color::Cyan => 6,
        Color::Gray => 7,
        Color::DarkGray => 8,
        Color::LightRed => 9,
        Color::LightGreen => 10,
        Color::LightYellow => 11,
        Color::LightBlue => 12,
        Color::LightMagenta => 13,
        Color::LightCyan => 14,
        Color::White => 15,
        Color::Indexed(i @ 0..16) => usize::from(i),
        Color::Reset | Color::Rgb(..) | Color::Indexed(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;
    use tfm_core::theme::find;

    #[test]
    fn buttons_and_fields_are_readable_in_every_theme() {
        for theme in tfm_core::theme::built_in() {
            let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 1));
            let all = buffer.area;
            buffer.set_string(0, 0, "a", Style::new().fg(Color::White).bg(Color::DarkGray));
            let field = Style::new().bg(Color::Indexed(8));
            buffer.set_string(2, 0, "a", field.fg(Color::White));
            buffer.set_string(3, 0, "a", field.fg(Color::Gray));
            apply(&mut buffer, all, Part::Dialog, theme, true);
            let rgb = |c| match c {
                Color::Rgb(r, g, b) => (r, g, b),
                c => panic!("{c:?}"),
            };
            let (text, button) = (rgb(buffer[(0, 0)].fg), rgb(buffer[(0, 0)].bg));
            let dialog = rgb(buffer[(1, 0)].bg);
            let (on_button, edge) = (contrast(text, button), contrast(button, dialog));
            // Text fields, and what an empty one means.
            let [typed, empty] =
                [2, 3].map(|x| contrast(rgb(buffer[(x, 0)].fg), rgb(buffer[(x, 0)].bg)));
            assert!(
                typed >= 4.5 && empty >= 2.9 && empty < typed,
                "{}: {typed:.1} {empty:.1}",
                theme.name
            );
            let edge_of_field = contrast(rgb(buffer[(2, 0)].bg), dialog);
            assert!(edge_of_field >= 1.1, "{}: {edge_of_field:.2}", theme.name);
            assert!(on_button >= 4.5 && edge >= 1.25, "{}: {on_button:.1} {edge:.2}", theme.name);
        }
    }

    #[test]
    fn replaces_colours_but_not_a_pictures_number() {
        let nord = find("Nord").unwrap();
        let rgb = |(r, g, b): Rgb| Color::Rgb(r, g, b);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 5, 1));
        buffer.set_string(0, 0, "a", Style::new().fg(Color::Cyan));
        buffer.set_string(1, 0, "b", Style::new().fg(Color::Black).bg(Color::Cyan));
        buffer.set_string(2, 0, "c", Style::new().fg(Color::Indexed(2)));
        let number = Style::new().fg(Color::Indexed(5));
        buffer[(3, 0)].set_symbol("\u{10eeee}\u{305}").set_style(number);
        let mut few = buffer.clone();
        let all = buffer.area;
        apply(&mut buffer, all, Part::Main, nord, true);
        let colours = |b: &Buffer, x: u16| (b[(x, 0)].fg, b[(x, 0)].bg);
        let back = rgb(nord.background);
        assert_eq!(colours(&buffer, 0), (rgb(nord.palette[6]), back));
        let cyan = nord.palette[6];
        assert_eq!(colours(&buffer, 1), (rgb(nord.text_on(cyan)), rgb(cyan)));
        assert_eq!(colours(&buffer, 2), (rgb(nord.palette[2]), back));
        assert_eq!(colours(&buffer, 3), (Color::Indexed(5), back));
        assert_eq!(colours(&buffer, 4), (rgb(nord.foreground), back));

        apply(&mut few, all, Part::Main, nord, false);
        for x in [0, 1, 2, 4] {
            let (fg, bg) = colours(&few, x);
            assert!(matches!((fg, bg), (Color::Indexed(16..), Color::Indexed(16..))));
        }
    }
}
