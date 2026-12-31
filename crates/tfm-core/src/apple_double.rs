//! The files in which macOS keeps the extended attributes of other files, where a disk or an archive
//! can't store them. In a ZIP file, the one of `folder/name` is `__MACOSX/folder/._name`.

use std::path::{Path, PathBuf};

/// The folder of a ZIP file that has these files.
pub const FOLDER: &str = "__MACOSX";
/// Larger ones aren't kept. Only old resource forks could be.
pub const MAX_SIZE: u64 = 64 * 1024 * 1024;

pub const FINDER_INFO: &str = "com.apple.FinderInfo";
pub const RESOURCE_FORK: &str = "com.apple.ResourceFork";

const MAGIC: u32 = 0x0005_1607;
const VERSION: u32 = 0x0002_0000;
const FINDER_INFO_ID: u32 = 9;
const RESOURCE_FORK_ID: u32 = 2;
const FINDER_INFO_LEN: usize = 32;
const ATTR: &[u8; 4] = b"ATTR";
/// Where the Finder info is, and the list of attributes after it.
const INFO_AT: usize = 50;
const LIST_AT: usize = 120;
/// Longer names aren't possible on macOS.
const MAX_NAME: usize = 127;

/// Extended attributes with their names.
pub type Attributes = Vec<(String, Vec<u8>)>;

/// Whether an attribute belongs to the file wherever it goes. Others are about this computer, or
/// tell where a file was downloaded, which nobody wants to pass on without knowing.
pub fn is_kept(name: &str) -> bool {
    const LEFT_OUT: [&str; 8] = [
        // tfm sets it itself, from the archive.
        "com.apple.quarantine",
        "com.apple.provenance",
        "com.apple.macl",
        "com.apple.decmpfs",
        "com.apple.rootless",
        "com.apple.lastuseddate",
        "com.apple.metadata:kMDItemWhereFroms",
        "com.apple.metadata:kMDItemDownloadedDate",
    ];
    // What follows "#" says how macOS syncs it.
    let base = name.split('#').next().unwrap_or(name);
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.contains('\0')
        && !base.starts_with("com.apple.system.")
        && !LEFT_OUT.contains(&base)
}

/// Where a ZIP file has the attributes of an item. `None` for what is in that folder itself.
pub fn place(item: &Path) -> Option<PathBuf> {
    let mut name = std::ffi::OsString::from("._");
    name.push(item.file_name()?);
    Some(folder_of(item)?.with_file_name(name))
}

/// Where a ZIP file has the attributes of everything in a folder.
pub fn folder_of(item: &Path) -> Option<PathBuf> {
    (!item.as_os_str().is_empty() && !item.starts_with(FOLDER))
        .then(|| Path::new(FOLDER).join(item))
}

/// The content of such a file.
pub fn write(attributes: &Attributes) -> Vec<u8> {
    let find = |wanted: &str| {
        let found = attributes.iter().find(|(name, _)| name == wanted);
        found.map_or(&[][..], |(_, value)| value)
    };
    let others = || attributes.iter().filter(|(n, _)| n != FINDER_INFO && n != RESOURCE_FORK);
    let entry_len = |name: &str| (11 + name.len() + 1).next_multiple_of(4);
    let values_at = LIST_AT + others().map(|(n, _)| entry_len(n)).sum::<usize>();
    let values_len = others().map(|(_, v)| v.len()).sum::<usize>();
    let end = values_at + values_len;
    let fork = find(RESOURCE_FORK);

    let mut out = Vec::with_capacity(end + fork.len());
    let long = |out: &mut Vec<u8>, n: usize| out.extend((n as u32).to_be_bytes());
    out.extend(MAGIC.to_be_bytes());
    out.extend(VERSION.to_be_bytes());
    out.extend(b"Mac OS X        ");
    out.extend(2u16.to_be_bytes());
    for (id, at, len) in
        [(FINDER_INFO_ID, INFO_AT, end - INFO_AT), (RESOURCE_FORK_ID, end, fork.len())]
    {
        out.extend(id.to_be_bytes());
        long(&mut out, at);
        long(&mut out, len);
    }
    let mut info = find(FINDER_INFO).to_vec();
    // With two empty bytes that align the rest.
    info.resize(FINDER_INFO_LEN, 0);
    out.extend(info);
    out.extend([0; 2]);
    out.extend(ATTR);
    out.extend([0; 4]);
    for n in [end, values_at, values_len] {
        long(&mut out, n);
    }
    out.extend([0; 14]);
    out.extend((others().count() as u16).to_be_bytes());
    let mut at = values_at;
    for (name, value) in others() {
        let start = out.len();
        long(&mut out, at);
        long(&mut out, value.len());
        out.extend([0, 0, name.len() as u8 + 1]);
        out.extend(name.as_bytes());
        out.resize(start + entry_len(name), 0);
        at += value.len();
    }
    for (_, value) in others() {
        out.extend(value);
    }
    out.extend(fork);
    out
}

/// The attributes in such a file that are kept, or `None` if it is something else or damaged.
pub fn read(data: &[u8]) -> Option<Attributes> {
    let bytes = |at: usize, len: usize| data.get(at..at.checked_add(len)?);
    let short = |at| Some(u16::from_be_bytes(bytes(at, 2)?.try_into().ok()?));
    let long = |at| Some(u32::from_be_bytes(bytes(at, 4)?.try_into().ok()?));
    if long(0)? != MAGIC {
        return None;
    }
    let mut found = Attributes::new();
    // Values may overlap in a file that was made to fill the memory.
    let mut left = data.len();
    let mut add = |name: &str, value: &[u8]| {
        left = left.checked_sub(value.len())?;
        if is_kept(name) && !found.iter().any(|(n, _)| n == name) {
            found.push((name.into(), value.into()));
        }
        Some(())
    };
    for i in 0..usize::from(short(24)?) {
        let entry = 26 + i * 12;
        let (id, at, len) = (long(entry)?, long(entry + 4)? as usize, long(entry + 8)? as usize);
        match id {
            RESOURCE_FORK_ID if len > 0 => add(RESOURCE_FORK, bytes(at, len)?)?,
            FINDER_INFO_ID => {
                let info = bytes(at, FINDER_INFO_LEN)?;
                if info.iter().any(|b| *b != 0) {
                    add(FINDER_INFO, info)?;
                }
                let list = at + FINDER_INFO_LEN + 2;
                if bytes(list, 4) != Some(ATTR) {
                    continue;
                }
                let mut entry = list + 36;
                for _ in 0..short(list + 34)? {
                    let (at, len) = (long(entry)? as usize, long(entry + 4)? as usize);
                    let name_len = usize::from(*data.get(entry + 10)?);
                    let name = bytes(entry + 11, name_len)?.strip_suffix(b"\0")?;
                    let name = std::str::from_utf8(name).ok()?;
                    // They have entries of their own.
                    if name != FINDER_INFO && name != RESOURCE_FORK {
                        add(name, bytes(at, len)?)?;
                    }
                    entry += (11 + name_len).next_multiple_of(4);
                }
            }
            _ => {}
        }
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some() -> Attributes {
        let mut info = vec![0; 32];
        info[8] = 4;
        vec![
            (RESOURCE_FORK.into(), b"fork".to_vec()),
            (FINDER_INFO.into(), info),
            ("com.apple.metadata:_kMDItemUserTags".into(), b"tags".to_vec()),
            ("user.empty".into(), Vec::new()),
            ("ü".into(), vec![1, 2, 3]),
        ]
    }

    fn sorted(mut attributes: Attributes) -> Attributes {
        attributes.sort();
        attributes
    }

    #[test]
    fn reads_what_it_writes() {
        assert_eq!(sorted(read(&write(&some())).unwrap()), sorted(some()));
        assert_eq!(read(&write(&Vec::new())), Some(Vec::new()));
    }

    #[test]
    fn damaged_files_do_no_harm() {
        let good = write(&some());
        for len in 0..good.len() {
            assert_eq!(read(&good[..len]), None, "{len}");
        }
        for at in 0..good.len() {
            for value in [0, 1, 0x7F, 0xFF] {
                let mut bad = good.clone();
                bad[at] = value;
                let found = read(&bad).unwrap_or_default();
                assert!(found.iter().map(|(_, v)| v.len()).sum::<usize>() <= bad.len());
            }
        }
    }

    #[test]
    fn what_is_about_this_computer_stays_here() {
        for name in ["com.apple.quarantine", "com.apple.lastuseddate#PS", "com.apple.system.x"] {
            assert!(!is_kept(name), "{name}");
            assert_eq!(read(&write(&vec![(name.into(), vec![1])])), Some(Vec::new()));
        }
        assert!(is_kept("com.apple.metadata:_kMDItemUserTags") && is_kept("user.x#S"));
    }

    #[test]
    fn places() {
        let place = |p: &str| super::place(Path::new(p));
        // As paths, because Windows has another separator.
        assert_eq!(place("a").as_deref(), Some(Path::new("__MACOSX/._a")));
        assert_eq!(place("d/a").as_deref(), Some(Path::new("__MACOSX/d/._a")));
        for none in ["", "__MACOSX", "__MACOSX/._a"] {
            assert_eq!(place(none), None, "{none}");
        }
    }
}
