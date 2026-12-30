//! Git support against real repositories in temporary folders. Remotes are folders too, so nothing
//! uses the network.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tfm_core::git::{self, Change, Head, Status, Upstream};

struct Repository {
    dir: tempfile::TempDir,
}

impl Repository {
    fn new() -> Repository {
        let r = Repository { dir: tempfile::tempdir().unwrap() };
        fs::create_dir(r.dir.path().join("work")).unwrap();
        r.git(&["init", "--quiet", "--initial-branch=main"]);
        r.settings(&r.root());
        r
    }

    /// With one commit of `a.txt`.
    fn with_commit() -> Repository {
        let r = Repository::new();
        r.commit("a.txt", "a\n");
        r
    }

    /// With one commit that is also in the remote `origin`.
    fn with_remote() -> Repository {
        let r = Repository::with_commit();
        run(r.dir.path(), &["init", "--quiet", "--bare", "--initial-branch=main", "remote"]);
        r.git(&["remote", "add", "origin", "../remote"]);
        r.git(&["push", "--quiet", "--set-upstream", "origin", "main"]);
        r
    }

    fn settings(&self, folder: &Path) {
        for (name, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            run(folder, &["config", name, value]);
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    fn git(&self, args: &[&str]) -> String {
        run(&self.root(), args)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.root().join(name), text).unwrap();
    }

    fn commit(&self, name: &str, text: &str) {
        self.write(name, text);
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--message", name]);
    }

    fn status(&self) -> Status {
        git::status(&self.root()).ok().unwrap().unwrap()
    }
}

fn run(folder: &Path, args: &[&str]) -> String {
    let out = Command::new("git").current_dir(folder).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_new_repository_has_a_branch() {
    let r = Repository::new();
    r.write("new.txt", "");
    let s = r.status();
    assert_eq!(s.head, Head::Branch("main".into()));
    assert_eq!((s.unborn(), s.upstream), (true, Upstream::None));
    assert_eq!(s.changes[0].change, Change::New);
}

#[test]
fn a_detached_head_shows_the_commit() {
    let r = Repository::with_commit();
    let id = r.git(&["rev-parse", "HEAD"]);
    r.git(&["checkout", "--quiet", "--detach"]);
    assert_eq!(r.status().head, Head::Detached(id[..7].into()));
}

#[test]
fn a_branch_without_its_upstream() {
    let r = Repository::with_remote();
    assert_eq!(r.status().upstream, Upstream::At { ahead: 0, behind: 0 });
    run(&r.dir.path().join("remote"), &["branch", "-m", "main", "other"]);
    r.git(&["fetch", "--quiet", "--prune"]);
    assert_eq!(r.status().upstream, Upstream::Gone);
}

#[test]
fn counts_ahead_and_behind() {
    let r = Repository::with_remote();
    r.commit("b.txt", "b");
    r.git(&["push", "--quiet"]);
    r.git(&["reset", "--quiet", "--hard", "HEAD~1"]);
    r.commit("c.txt", "c");
    r.commit("d.txt", "d");
    assert_eq!(r.status().upstream, Upstream::At { ahead: 2, behind: 1 });
}

#[test]
fn outside_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(git::find_repository(dir.path()), None);
    assert!(git::status(dir.path()).ok().unwrap().is_none());
}

#[test]
fn inside_the_git_folder() {
    let r = Repository::with_commit();
    assert!(git::status(&r.root().join(".git")).ok().unwrap().is_none());
}

#[test]
fn a_damaged_repository_is_a_problem() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".git/HEAD"), "nonsense").unwrap();
    // Git doesn't take it for a repository at all.
    assert_eq!(git::find_repository(dir.path()), Some(dir.path()));
    assert!(!matches!(git::status(dir.path()), Ok(Some(_))));
}

#[test]
fn from_a_subfolder() {
    let r = Repository::with_commit();
    fs::create_dir(r.root().join("sub")).unwrap();
    r.write("sub/new.txt", "");
    r.write("a.txt", "changed");
    let sub = r.root().join("sub");
    assert_eq!(git::find_repository(&sub), Some(r.root().as_path()));
    let s = git::status(&sub).ok().unwrap().unwrap();
    assert_eq!(s.root.canonicalize().unwrap(), r.root().canonicalize().unwrap());
    let files: Vec<_> = s.changes.iter().map(|c| (c.path.as_path(), c.change)).collect();
    assert_eq!(
        files,
        [(Path::new("a.txt"), Change::Modified), (Path::new("sub/new.txt"), Change::New)]
    );
}

#[cfg(unix)]
#[test]
fn reading_status_runs_no_fsmonitor() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repository::with_commit();
    let script = r.dir.path().join("monitor");
    let trace = r.dir.path().join("trace");
    fs::write(&script, format!("#!/bin/sh\ntouch '{}'\n", trace.display())).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    r.git(&["config", "core.fsmonitor", script.to_str().unwrap()]);
    r.status();
    assert!(!trace.exists());
}

#[test]
fn a_refusal_is_a_problem() {
    let r = Repository::with_commit();
    // As for a repository of another user, git refuses to work with it.
    r.git(&["config", "core.repositoryFormatVersion", "99"]);
    assert!(matches!(git::status(&r.root()), Err(git::Problem::Failed(_))));
}

/// APFS refuses names that aren't UTF-8.
#[cfg(target_os = "linux")]
#[test]
fn names_that_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let r = Repository::new();
    let name = std::ffi::OsStr::from_bytes(b"caf\xe9");
    fs::write(r.root().join(name), "").unwrap();
    assert_eq!(r.status().changes[0].path, Path::new(name));
}
