//! Places on servers as paths: `sftp://web/var/www` is the folder `/var/www` of the server `web`.
//!
//! Such a path is relative for the system, and its first component is `sftp:`. tfm's own paths are
//! always absolute otherwise, so the two can't be confused.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

const SCHEME: &str = "sftp:";

/// A path as people type it, with the scheme in small letters.
pub fn typed(text: &str) -> std::borrow::Cow<'_, str> {
    match text.split_once("//") {
        Some((scheme, rest)) if scheme != SCHEME && scheme.eq_ignore_ascii_case(SCHEME) => {
            format!("{SCHEME}//{rest}").into()
        }
        _ => text.into(),
    }
}

/// The server's name and the components below it.
fn parts(path: &Path) -> Option<(&str, std::path::Components<'_>)> {
    let mut parts = path.components();
    let scheme = parts.next()? == Component::Normal(SCHEME.as_ref());
    match parts.next()? {
        Component::Normal(server) if scheme => Some((server.to_str()?, parts)),
        _ => None,
    }
}

pub fn is_remote(path: &Path) -> bool {
    parts(path).is_some()
}

/// The server's name and the path there, which begins with a slash.
pub fn split(path: &Path) -> Option<(String, Vec<u8>)> {
    let (server, rest) = parts(path)?;
    let mut there = Vec::new();
    for part in rest {
        there.push(b'/');
        there.extend(part.as_os_str().as_encoded_bytes());
    }
    if there.is_empty() {
        there.push(b'/');
    }
    Some((server.into(), there))
}

/// The path on its server, which begins with a slash. `None` for a path on this computer.
pub fn on_server(path: &Path) -> Option<PathBuf> {
    let (_, rest) = parts(path)?;
    Some(Path::new("/").join(rest.as_path()))
}

/// A name from a server, if this system can have it in a path.
pub fn name(bytes: &[u8]) -> Option<&OsStr> {
    #[cfg(unix)]
    let name: &OsStr = std::os::unix::ffi::OsStrExt::from_bytes(bytes);
    #[cfg(not(unix))]
    let name: &OsStr = std::str::from_utf8(bytes).ok()?.as_ref();
    // Not "..", nothing with a separator, and no drive.
    let mut parts = Path::new(name).components();
    let single = parts.next() == Some(Component::Normal(name)) && parts.next().is_none();
    (single && !bytes.contains(&0)).then_some(name)
}

/// The reverse of [`split`]. `None` if this system can't have a name in a path.
pub fn join(server: &str, path: &[u8]) -> Option<PathBuf> {
    let mut joined = PathBuf::from(format!("{SCHEME}//{server}"));
    for part in path.split(|&b| b == b'/').filter(|p| !p.is_empty() && *p != b".") {
        joined.push(name(part)?);
    }
    Some(joined)
}

/// Whether this is the root folder of a server, which has nothing above it.
pub fn is_top(path: &Path) -> bool {
    parts(path).is_some_and(|(_, mut rest)| rest.next().is_none())
}

/// Resolves "." and "..", without leaving the server.
pub fn normalize(path: &Path) -> PathBuf {
    let Some((server, rest)) = parts(path) else { return path.to_path_buf() };
    let top = PathBuf::from(format!("{SCHEME}//{server}"));
    let mut normal = top.clone();
    for part in rest {
        match part {
            Component::ParentDir if normal != top => {
                normal.pop();
            }
            Component::Normal(name) => normal.push(name),
            _ => {}
        }
    }
    normal
}

/// The path as text to edit, the same on every system for a server.
pub fn text(path: &Path) -> String {
    match split(path) {
        Some((server, there)) => format!("{SCHEME}//{server}{}", String::from_utf8_lossy(&there)),
        None => path.to_string_lossy().into_owned(),
    }
}

/// The path as text for the user, safe to draw.
pub fn show(path: &Path) -> String {
    crate::panel::display(text(path).as_ref())
}

/// Whether a name can stand for a server in a path, and be given to ssh without being taken for an
/// option.
pub fn is_server_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.starts_with('-')
        && !name.contains(|c: char| c == '/' || c == '\\' || c.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn both(path: &str) -> Option<(String, String)> {
        split(Path::new(path)).map(|(s, p)| (s, String::from_utf8(p).unwrap()))
    }

    #[test]
    fn splits_and_joins() {
        let ok = |server: &str, path: &str| Some((server.to_string(), path.to_string()));
        assert_eq!(both("sftp://web/var/www"), ok("web", "/var/www"));
        assert_eq!(both("sftp://web"), ok("web", "/"));
        assert_eq!(both("sftp://web/"), ok("web", "/"));
        assert_eq!(on_server(Path::new("sftp://web/var/www")).unwrap(), Path::new("/var/www"));
        assert_eq!(on_server(Path::new("sftp://web")).unwrap(), Path::new("/"));
        assert_eq!(on_server(Path::new("/var/www")), None);
        // What `Path::join` makes of it on Windows, and what normalizing leaves on Unix.
        assert_eq!(split(&Path::new("sftp://web").join("a")).unwrap().1, b"/a");
        for local in ["/sftp:/web", "/etc", "web", "", "sftp:", "sftp://"] {
            assert_eq!(both(local), None, "{local}");
        }
        assert!(is_remote(Path::new("sftp://web/a")) && !is_remote(Path::new("/sftp:/web")));
        assert_eq!(join("web", b"/var/www").unwrap(), Path::new("sftp://web/var/www"));
        assert_eq!(join("web", b"/").unwrap(), Path::new("sftp://web"));
    }

    #[test]
    fn the_scheme_can_be_typed_in_capitals() {
        assert_eq!(typed("SFTP://Web/A//b"), "sftp://Web/A//b");
        assert_eq!(typed("Sftp://web"), "sftp://web");
        for same in ["sftp://web", "SFTP:/web", "a/SFTP://web", "/SFTP://web", ""] {
            assert_eq!(typed(same), same);
        }
    }

    #[cfg(unix)]
    #[test]
    fn keeps_names_that_are_not_text() {
        let path = join("web", b"/a\xff b").unwrap();
        assert_eq!(split(&path).unwrap().1, b"/a\xff b");
    }

    /// Joined to a folder on a server, such a name would be a file on this computer.
    #[cfg(windows)]
    #[test]
    fn a_name_never_leads_to_a_drive() {
        for bad in ["C:x", "c:", "C:\\x", "a\\b", "\\x"] {
            assert_eq!(name(bad.as_bytes()), None, "{bad}");
            assert_eq!(join("web", format!("/a/{bad}").as_bytes()), None, "{bad}");
        }
        let path = join("web", b"/a/bc:d").unwrap();
        assert_eq!(split(&path).unwrap().1, b"/a/bc:d");
    }

    #[test]
    fn dots_stay_on_the_server() {
        let normal = |p: &str| normalize(Path::new(p));
        assert_eq!(normal("sftp://web/a/../../.."), Path::new("sftp://web"));
        assert_eq!(normal("sftp://web/a/./b/../c"), Path::new("sftp://web/a/c"));
        assert_eq!(normal("sftp://web/.."), Path::new("sftp://web"));
    }

    #[test]
    fn the_top_is_the_server_itself() {
        assert!(is_top(Path::new("sftp://web")) && is_top(Path::new("sftp://web/")));
        assert!(!is_top(Path::new("sftp://web/a")) && !is_top(Path::new("/")));
    }

    #[test]
    fn shows_slashes_everywhere() {
        let path = Path::new("sftp://web").join("a").join("b\nc");
        assert_eq!(show(&path), "sftp://web/a/b\u{fffd}c");
        assert_eq!(show(Path::new("sftp://web")), "sftp://web/");
    }

    #[test]
    fn server_names() {
        for good in ["web", "nas.local", "My NAS", "203.0.113.7", "deploy@web"] {
            assert!(is_server_name(good), "{good}");
        }
        for bad in ["", ".", "..", "-oProxyCommand=x", "a/b", "a\\b", "a\n", "a\u{7f}"] {
            assert!(!is_server_name(bad), "{bad:?}");
        }
    }
}
