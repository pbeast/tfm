//! Themes. A theme is a terminal's colour scheme: the 16 colours of the palette, and the normal
//! text and background. tfm draws with nothing else, so that is all a theme needs. It can give
//! some areas of the screen colours of their own.

use std::sync::LazyLock;
use toml_edit::{DocumentMut, Item, TableLike};

pub type Rgb = (u8, u8, u8);

/// What "no theme" is called: the terminal's own colours.
pub const TERMINAL: &str = "Terminal";

const BRIGHT_BLACK: usize = 8;
/// Contrast that secondary text and borders need, as in the web's accessibility guidelines for
/// large text.
const READABLE: f64 = 3.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: String,
    pub foreground: Rgb,
    pub background: Rgb,
    /// Black, red, green, yellow, blue, magenta, cyan, white, and then the bright ones.
    pub palette: [Rgb; 16],
    /// The command line, and the messages above it.
    pub command: Option<Area>,
    /// The F-keys in the bottom line.
    pub keys: Option<Area>,
    pub dialog: Option<Area>,
}

/// An area with its own colours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Area {
    pub foreground: Rgb,
    pub background: Rgb,
    /// Borders, and the names of keys.
    pub accent: Rgb,
    pub accent_background: Rgb,
    /// Secondary text.
    pub dim: Rgb,
}

/// To add a theme, add its file here.
static BUILT_IN: LazyLock<Vec<Theme>> = LazyLock::new(|| {
    let files = [
        include_str!("../themes/ayu-dark.toml"),
        include_str!("../themes/catppuccin-latte.toml"),
        include_str!("../themes/catppuccin-macchiato.toml"),
        include_str!("../themes/catppuccin-mocha.toml"),
        include_str!("../themes/dracula.toml"),
        include_str!("../themes/everforest-dark.toml"),
        include_str!("../themes/github-dark.toml"),
        include_str!("../themes/gruvbox-dark.toml"),
        include_str!("../themes/kanagawa.toml"),
        include_str!("../themes/monokai.toml"),
        include_str!("../themes/night-owl.toml"),
        include_str!("../themes/nord.toml"),
        include_str!("../themes/norton-commander.toml"),
        include_str!("../themes/one-dark.toml"),
        include_str!("../themes/rose-pine.toml"),
        include_str!("../themes/solarized-dark.toml"),
        include_str!("../themes/solarized-light.toml"),
        include_str!("../themes/tokyo-night.toml"),
    ];
    let mut themes: Vec<Theme> = files.iter().filter_map(|f| Theme::parse(f).ok()).collect();
    themes.sort_by_key(|t| t.name.to_lowercase());
    themes
});

/// The themes that come with tfm, by name.
pub fn built_in() -> &'static [Theme] {
    &BUILT_IN
}

pub fn find(name: &str) -> Option<&'static Theme> {
    built_in().iter().find(|t| t.name.eq_ignore_ascii_case(name))
}

impl Theme {
    /// Reads a theme file. Ignores what it doesn't know, for files made for later versions.
    pub fn parse(text: &str) -> Result<Theme, String> {
        let file: DocumentMut = text.parse().map_err(|e| format!("not valid TOML: {e}"))?;
        let name = file.get("name").and_then(Item::as_str).map(str::trim).unwrap_or_default();
        if name.is_empty() {
            return Err("the theme has no name".into());
        }
        let foreground = colour(file.as_table(), "foreground")?;
        let background = colour(file.as_table(), "background")?;
        let palette = file.get("palette").and_then(Item::as_array);
        let palette: Option<Vec<Rgb>> =
            palette.and_then(|p| p.iter().map(|c| hex(c.as_str()?)).collect());
        let mut palette: [Rgb; 16] = palette
            .and_then(|p| p.try_into().ok())
            .ok_or("palette must be 16 colours such as \"#2e3440\"")?;
        // In some schemes this colour is close to the background, but tfm uses it for borders and
        // secondary text.
        if contrast(palette[BRIGHT_BLACK], background) < READABLE {
            palette[BRIGHT_BLACK] = (0..=20)
                .map(|step| mix(background, foreground, f64::from(step) / 20.0))
                .find(|c| contrast(*c, background) >= READABLE)
                .unwrap_or(foreground);
        }
        let area = |key: &str| {
            let Some(item) = file.get(key) else { return Ok(None) };
            let table = item.as_table_like().ok_or_else(|| format!("{key} must be a table"))?;
            Area::parse(table).map(Some).map_err(|e| format!("{key}: {e}"))
        };
        Ok(Theme {
            name: name.into(),
            foreground,
            background,
            palette,
            command: area("command")?,
            keys: area("keys")?,
            dialog: area("dialog")?,
        })
    }

    /// The most readable colour for text on one of the theme's other colours.
    pub fn text_on(&self, background: Rgb) -> Rgb {
        [self.palette[0], self.palette[7], self.palette[15], self.foreground, self.background]
            .into_iter()
            .max_by(|a, b| contrast(*a, background).total_cmp(&contrast(*b, background)))
            .unwrap_or(self.foreground)
    }
}

impl Area {
    fn parse(table: &dyn TableLike) -> Result<Area, String> {
        let background = colour(table, "background")?;
        let accent_background = match table.contains_key("accent_background") {
            true => colour(table, "accent_background")?,
            false => background,
        };
        Ok(Area {
            foreground: colour(table, "foreground")?,
            background,
            accent: colour(table, "accent")?,
            accent_background,
            dim: colour(table, "dim")?,
        })
    }
}

fn colour(table: &dyn TableLike, key: &str) -> Result<Rgb, String> {
    let text = table.get(key).and_then(Item::as_str);
    text.and_then(hex).ok_or_else(|| format!("{key} must be a colour such as \"#2e3440\""))
}

/// "#2e3440" as a colour.
fn hex(text: &str) -> Option<Rgb> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let part = |i: usize| u8::from_str_radix(&digits[i..i + 2], 16).ok();
    Some((part(0)?, part(2)?, part(4)?))
}

pub fn mix(a: Rgb, b: Rgb, share: f64) -> Rgb {
    let part = |a: u8, b: u8| (f64::from(a) + (f64::from(b) - f64::from(a)) * share).round() as u8;
    (part(a.0, b.0), part(a.1, b.1), part(a.2, b.2))
}

/// From 1 (the same) to 21 (black and white), as the web's accessibility guidelines define it.
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    let luminance = |c: Rgb| {
        let part = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * part(c.0) + 0.7152 * part(c.1) + 0.0722 * part(c.2)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The nearest colour that all terminals with 256 colours share: the first 16 depend on the
/// terminal.
pub fn nearest_256(c: Rgb) -> u8 {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let cube = (0..216u8).map(|i| {
        let level = |n: u8| LEVELS[usize::from(n % 6)];
        (16 + i, (level(i / 36), level(i / 6), level(i)))
    });
    let greys = (0..24u8).map(|i| (232 + i, (8 + 10 * i, 8 + 10 * i, 8 + 10 * i)));
    let distance = |o: Rgb| {
        let part = |a: u8, b: u8| u32::from(a.abs_diff(b)).pow(2);
        part(c.0, o.0) + part(c.1, o.1) + part(c.2, o.2)
    };
    cube.chain(greys).min_by_key(|(_, o)| distance(*o)).map_or(16, |(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, foreground: &str, colours: usize) -> String {
        let palette = vec!["\"#102030\""; colours].join(", ");
        format!(
            "name = \"{name}\"\nforeground = \"{foreground}\"\nbackground = \"#000000\"\n\
             palette = [{palette}]\n"
        )
    }

    #[test]
    fn built_in_themes_are_complete_and_readable() {
        let names: Vec<&str> = built_in().iter().map(|t| t.name.as_str()).collect();
        let expected = [
            "Ayu Dark",
            "Catppuccin Latte",
            "Catppuccin Macchiato",
            "Catppuccin Mocha",
            "Dracula",
            "Everforest Dark",
            "GitHub Dark",
            "Gruvbox Dark",
            "Kanagawa",
            "Monokai",
            "Night Owl",
            "Nord",
            "Norton Commander",
            "One Dark",
            "Rose Pine",
            "Solarized Dark",
            "Solarized Light",
            "Tokyo Night",
        ];
        assert_eq!(names, expected);
        for t in built_in() {
            let dim = contrast(t.palette[BRIGHT_BLACK], t.background);
            assert!(dim >= READABLE, "{}: {dim}", t.name);
            // The cursor, danger buttons, and search matches.
            for i in [6, 1, 3] {
                let text = contrast(t.text_on(t.palette[i]), t.palette[i]);
                assert!(text >= READABLE, "{} on {i}: {text}", t.name);
            }
            for a in [&t.command, &t.keys, &t.dialog].into_iter().flatten() {
                assert!(contrast(a.foreground, a.background) >= READABLE, "{}", t.name);
                assert!(contrast(a.dim, a.background) >= READABLE, "{}", t.name);
                assert!(contrast(a.accent, a.accent_background) >= READABLE, "{}", t.name);
            }
        }
        assert_eq!(find("nord").unwrap().background, (0x2e, 0x34, 0x40));
        assert!(find("Terminal").is_none());
    }

    #[test]
    fn refuses_incomplete_themes() {
        assert!(Theme::parse(&file("A", "#ffffff", 16)).is_ok());
        assert!(Theme::parse(&format!("future = 1\n{}", file("A", "#ffffff", 16))).is_ok());
        assert!(Theme::parse(&file("A", "#ffffff", 15)).unwrap_err().contains("16"));
        assert!(Theme::parse(&file("A", "#12345", 16)).unwrap_err().contains("foreground"));
        assert!(Theme::parse(&file("A", "#ééé", 16)).is_err());
        assert!(Theme::parse(&file(" ", "#ffffff", 16)).unwrap_err().contains("name"));
        assert!(Theme::parse("name = ").is_err());
        let area = format!("{}[dialog]\nforeground = \"#ffffff\"\n", file("A", "#ffffff", 16));
        assert!(Theme::parse(&area).unwrap_err().starts_with("dialog: background"));
    }

    #[test]
    fn finds_the_nearest_shared_colour() {
        assert_eq!(nearest_256((255, 0, 0)), 196);
        assert_eq!(nearest_256((0, 0, 0)), 16);
        assert_eq!(nearest_256((9, 9, 9)), 232);
        assert_eq!(nearest_256((95, 135, 175)), 67);
    }
}
