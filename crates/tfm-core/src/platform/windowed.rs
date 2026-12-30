//! Finds out whether a Windows program has windows of its own instead of using the terminal, so
//! that tfm needn't wait for it. Built for tests on every system.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Goes by the kind of program ("subsystem") in the header of an .exe file.
pub fn is_windowed(program: &Path) -> bool {
    const WINDOWS_GUI: u16 = 2;
    subsystem(program).is_ok_and(|s| s == Some(WINDOWS_GUI))
}

fn subsystem(program: &Path) -> io::Result<Option<u16>> {
    let mut file = File::open(program)?;
    let mut dos = [0; 64];
    file.read_exact(&mut dos)?;
    if !dos.starts_with(b"MZ") {
        return Ok(None);
    }
    let start = u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]);
    file.seek(SeekFrom::Start(start.into()))?;
    // The signature, the 20 bytes of the file header, and the optional header up to the subsystem,
    // which is at the same place in 32-bit and 64-bit programs.
    let mut header = [0; 4 + 20 + 70];
    file.read_exact(&mut header)?;
    Ok(header.starts_with(b"PE\0\0").then(|| u16::from_le_bytes([header[92], header[93]])))
}

/// The program that `cmd` would start for a command line, or `None` if that isn't certain or the
/// line does more than that. `folders` are the current one and those in `PATH`, and `extensions`
/// is `PATHEXT`.
pub fn program_of(line: &str, folders: &[PathBuf], extensions: &str) -> Option<PathBuf> {
    if line.contains(['&', '|', '<', '>', '^', '%', '\n']) {
        return None;
    }
    let line = line.trim();
    let word = match line.strip_prefix('"') {
        Some(rest) => rest.split_once('"')?.0,
        None => line.split_whitespace().next()?,
    };
    let extensions: Vec<_> = extensions.split(';').filter(|e| !e.is_empty()).collect();
    let lower = word.to_lowercase();
    let complete = extensions.iter().any(|e| lower.ends_with(&e.to_lowercase()));
    let mut names: Vec<_> = extensions.iter().map(|e| format!("{word}{e}")).collect();
    if complete {
        names.insert(0, word.into());
    }
    // A path is only looked up from the current folder.
    let folders = if word.contains(['/', '\\', ':']) { folders.get(..1)? } else { folders };
    folders.iter().flat_map(|f| names.iter().map(|n| f.join(n))).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const EXTENSIONS: &str = ".COM;.EXE;.BAT;.CMD";

    fn program(subsystem: u16) -> Vec<u8> {
        let mut data = vec![0; 0x200];
        data[..2].copy_from_slice(b"MZ");
        data[0x3c] = 0x80;
        data[0x80..0x84].copy_from_slice(b"PE\0\0");
        data[0x80 + 24 + 68..][..2].copy_from_slice(&subsystem.to_le_bytes());
        data
    }

    #[test]
    fn tells_windowed_programs_from_console_ones() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.exe");
        let mut far_header = program(2);
        far_header[0x3c..0x40].fill(0xff);
        for (data, windowed) in [
            (program(2), true),
            (program(3), false),
            (program(2)[..0x90].to_vec(), false),
            (far_header, false),
            (b"@echo off".to_vec(), false),
            (Vec::new(), false),
        ] {
            fs::write(&file, data).unwrap();
            assert_eq!(is_windowed(&file), windowed);
        }
        assert!(!is_windowed(&dir.path().join("missing.exe")));
        assert!(!is_windowed(dir.path()));
    }

    #[test]
    fn finds_the_program_of_a_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let [here, bin] = ["here", "bin"].map(|n| dir.path().join(n));
        for f in [&here, &bin] {
            fs::create_dir(f).unwrap();
        }
        for file in
            [here.join("a.exe"), bin.join("a.exe"), bin.join("my app.exe"), bin.join("b.cmd")]
        {
            fs::write(file, "").unwrap();
        }
        fs::write(bin.join("notes.txt"), "").unwrap();
        fs::write(bin.join("v1.2.exe"), "").unwrap();
        let folders = [here.clone(), bin.clone()];
        let find = |line: &str| program_of(line, &folders, EXTENSIONS);
        let is = |line: &str, path: PathBuf| {
            let found = find(line).unwrap_or_else(|| panic!("{line} not found"));
            assert_eq!(
                found.to_string_lossy().to_lowercase(),
                path.to_string_lossy().to_lowercase()
            );
        };
        is("a", here.join("a.exe"));
        is("  a.exe some.txt", here.join("a.exe"));
        is("\"my app\" x", bin.join("my app.exe"));
        is("b", bin.join("b.cmd"));
        is("v1.2", bin.join("v1.2.exe"));
        is(&format!("\"{}\"", bin.join("a").display()), bin.join("a.exe"));
        for line in ["", "missing", "notes.txt", "\"a"] {
            assert_eq!(find(line), None, "{line}");
        }
    }

    /// Output or a second command needs the terminal.
    #[test]
    fn a_line_that_does_more_than_start_a_program_has_none() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.exe"), "").unwrap();
        let folders = [dir.path().to_path_buf()];
        for line in ["a & dir", "a | more", "a > x.txt", "a < x.txt", "a && b", "%A%", "^a"] {
            assert_eq!(program_of(line, &folders, EXTENSIONS), None, "{line}");
        }
    }
}
