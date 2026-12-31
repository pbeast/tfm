//! Git support against real repositories in temporary folders. Remotes are folders too, so nothing
//! uses the network.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use tfm_core::git::history::{Commit, Label, history, show};
use tfm_core::git::{self, Change, Changed, Head, Section, Status, Upstream};

/// Nobody stops the command.
static GO_ON: AtomicBool = AtomicBool::new(false);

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

    /// The files of a section, with their letters.
    fn files(&self, section: Section) -> Vec<String> {
        let status = self.status();
        let files = status.section(section).iter();
        files.map(|f| format!("{} {}", f.change.letter(), f.path.to_str().unwrap())).collect()
    }

    fn file(&self, section: Section, name: &str) -> Changed {
        let status = self.status();
        let mut files = status.section(section).iter();
        files.find(|f| f.path == Path::new(name)).expect(name).clone()
    }

    fn stage(&self, name: &str) {
        git::stage(&self.root(), &[self.file(Section::Changes, name)], &GO_ON).unwrap();
    }

    fn unstage(&self, name: &str) {
        git::unstage(&self.root(), &[self.file(Section::Staged, name)], &GO_ON).unwrap();
    }

    fn diff(&self, section: Section, name: &str) -> String {
        let diff = git::diff(&self.root(), &self.file(section, name), section, &GO_ON).unwrap();
        String::from_utf8(diff).unwrap()
    }

    /// Runs commands made for the user's terminal, as long as they succeed.
    fn run(&self, commands: Vec<Command>) -> bool {
        commands.into_iter().all(|mut c| c.output().unwrap().status.success())
    }

    /// Another clone of the remote.
    fn clone(&self) -> PathBuf {
        run(self.dir.path(), &["clone", "--quiet", "remote", "clone"]);
        let clone = self.dir.path().join("clone");
        self.settings(&clone);
        clone
    }

    fn fetch(&self) -> Result<(), git::Problem> {
        git::fetch(&self.root(), &AtomicBool::new(false))
    }

    fn history(&self) -> Vec<Commit> {
        history(&self.status()).unwrap()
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

use Section::{Changes, Conflicts, Staged};

#[test]
fn stages_and_unstages_every_kind_of_change() {
    let r = Repository::with_commit();
    r.commit("gone.txt", "gone");
    r.commit("old.txt", "a text that git recognizes after renaming\n");
    r.write("a.txt", "changed");
    r.write("new.txt", "");
    fs::remove_file(r.root().join("gone.txt")).unwrap();
    let before = r.files(Changes);
    assert_eq!(before, ["M a.txt", "D gone.txt", "U new.txt"]);
    for name in ["a.txt", "gone.txt", "new.txt"] {
        r.stage(name);
    }
    assert_eq!(r.files(Staged), ["M a.txt", "D gone.txt", "A new.txt"]);
    assert!(r.files(Changes).is_empty());
    for name in ["a.txt", "gone.txt", "new.txt"] {
        r.unstage(name);
    }
    assert_eq!(r.files(Changes), before);
    // Both names belong to one change.
    r.git(&["mv", "old.txt", "renamed.txt"]);
    assert_eq!(r.files(Staged), ["R renamed.txt"]);
    r.unstage("renamed.txt");
    assert!(r.files(Staged).is_empty());
}

#[test]
fn stages_before_the_first_commit() {
    let r = Repository::new();
    r.write("a.txt", "");
    r.stage("a.txt");
    assert_eq!(r.files(Staged), ["A a.txt"]);
    r.unstage("a.txt");
    assert_eq!(r.files(Changes), ["U a.txt"]);
}

#[test]
fn unusual_names_mean_only_that_file() {
    let r = Repository::new();
    r.write("other.txt", "");
    let mut names = vec!["a b", "-x", "[o]ther.txt"];
    if cfg!(unix) {
        names.extend(["*", "new\nline", "quote\"", ":(top)x"]);
    }
    for name in names {
        r.write(name, "text\n");
        r.stage(name);
        assert_eq!(r.files(Staged), [format!("A {name}")]);
        assert!(r.diff(Staged, name).contains("+text"), "{name}");
        r.unstage(name);
        assert!(r.files(Staged).is_empty());
    }
}

#[test]
fn a_diff_shows_only_its_section() {
    let r = Repository::with_commit();
    r.write("a.txt", "a\nstaged\n");
    r.stage("a.txt");
    r.write("a.txt", "a\nstaged\nlater\n");
    let (staged, changes) = (r.diff(Staged, "a.txt"), r.diff(Changes, "a.txt"));
    assert!(staged.contains("+staged") && !staged.contains("later"));
    assert!(changes.contains("+later") && !changes.contains("+staged"));
}

#[test]
fn a_conflict_is_resolved_by_staging() {
    let r = Repository::with_commit();
    r.git(&["checkout", "--quiet", "-b", "other"]);
    r.commit("a.txt", "theirs\n");
    r.git(&["checkout", "--quiet", "main"]);
    r.commit("a.txt", "ours\n");
    let merge = Command::new("git").current_dir(r.root()).args(["merge", "other"]).output();
    assert!(!merge.unwrap().status.success());
    assert_eq!(r.files(Conflicts), ["! a.txt"]);
    assert!(r.diff(Conflicts, "a.txt").contains("theirs"));
    assert!(git::has_conflict_markers(&r.root().join("a.txt")));
    r.write("a.txt", "both\n");
    assert!(!git::has_conflict_markers(&r.root().join("a.txt")));
    git::stage(&r.root(), &[r.file(Conflicts, "a.txt")], &GO_ON).unwrap();
    assert_eq!(r.files(Staged), ["M a.txt"]);
}

#[test]
fn commits_with_exactly_this_message() {
    let r = Repository::new();
    r.write("a.txt", "");
    r.write("b.txt", "");
    r.stage("a.txt");
    let message = "-m \"quoted\" #1 $HOME";
    assert!(r.run(git::commit_commands(&r.root(), message, false).unwrap()));
    assert_eq!(r.git(&["log", "--format=%B"]).trim(), message);
    assert_eq!(r.files(Changes), ["U b.txt"]);
    // Everything, with new files.
    r.write("a.txt", "changed");
    assert!(r.run(git::commit_commands(&r.root(), "#2", true).unwrap()));
    assert_eq!(r.git(&["log", "-1", "--format=%B"]).trim(), "#2");
    assert_eq!(r.status().changed_files(), 0);
    let empty = git::commit_commands(&r.root(), "  ", false).unwrap();
    assert_eq!(empty[0].get_args().collect::<Vec<_>>(), ["commit"]);
}

#[cfg(unix)]
#[test]
fn a_hook_can_refuse_a_commit() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repository::with_commit();
    let hook = r.root().join(".git/hooks/pre-commit");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    r.write("a.txt", "changed");
    assert!(!r.run(git::commit_commands(&r.root(), "no", true).unwrap()));
    assert_eq!(r.files(Staged), ["M a.txt"]);
}

#[test]
fn publishes_pushes_fetches_and_pulls() {
    let r = Repository::with_remote();
    assert_eq!(git::remotes(&r.root()).unwrap(), ["origin"]);
    r.git(&["checkout", "--quiet", "-b", "new"]);
    r.commit("b.txt", "b");
    assert_eq!(r.status().upstream, Upstream::None);
    assert!(r.run(vec![git::push_command(&r.root(), Some("origin")).unwrap()]));
    assert_eq!(r.status().upstream, Upstream::At { ahead: 0, behind: 0 });
    r.commit("c.txt", "c");
    assert!(r.run(vec![git::push_command(&r.root(), None).unwrap()]));
    assert_eq!(r.status().upstream, Upstream::At { ahead: 0, behind: 0 });

    let other = r.clone();
    run(&other, &["checkout", "--quiet", "new"]);
    fs::write(other.join("d.txt"), "").unwrap();
    run(&other, &["add", "--all"]);
    run(&other, &["commit", "--quiet", "--message", "d"]);
    run(&other, &["push", "--quiet"]);
    r.fetch().unwrap();
    assert_eq!(r.status().upstream, Upstream::At { ahead: 0, behind: 1 });
    // The user may still need what the last fetch of their own left there.
    assert!(!r.root().join(".git/FETCH_HEAD").exists());
    assert!(r.run(vec![git::pull_command(&r.root()).unwrap()]));
    assert!(r.root().join("d.txt").exists());
}

#[test]
fn fetching_can_fail_or_have_nothing_to_do() {
    let r = Repository::with_commit();
    assert_eq!(git::remotes(&r.root()).unwrap(), Vec::<String>::new());
    r.fetch().unwrap();
    r.git(&["remote", "add", "origin", "../missing"]);
    assert!(matches!(r.fetch(), Err(git::Problem::Failed(_))));
}

#[cfg(unix)]
#[test]
fn fetching_can_be_cancelled_and_never_asks() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repository::with_commit();
    // Plays ssh: writes down its arguments, and then hangs.
    let (ssh, trace) = (r.dir.path().join("ssh"), r.dir.path().join("trace"));
    let script = format!("#!/bin/sh\necho \"$@\" > '{}'\nexec sleep 30\n", trace.display());
    fs::write(&ssh, script).unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
    r.git(&["config", "core.sshCommand", ssh.to_str().unwrap()]);
    r.git(&["config", "ssh.variant", "ssh"]);
    r.git(&["remote", "add", "origin", "ssh://nobody@invalid.invalid/x"]);
    let cancel = AtomicBool::new(false);
    let start = std::time::Instant::now();
    std::thread::scope(|s| {
        let fetch = s.spawn(|| git::fetch(&r.root(), &cancel));
        while !fs::read_to_string(&trace).is_ok_and(|t| t.ends_with('\n')) {
            assert!(start.elapsed().as_secs() < 20 && !fetch.is_finished());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(fetch.join().unwrap().is_err());
    });
    assert!(start.elapsed().as_secs() < 20);
    assert!(fs::read_to_string(&trace).unwrap().contains("-o BatchMode=yes"));
}

#[test]
fn knows_that_a_merge_is_waiting() {
    let r = Repository::with_commit();
    assert!(!git::is_merging(&r.root()));
    r.git(&["checkout", "--quiet", "-b", "other"]);
    r.commit("b.txt", "b");
    r.git(&["checkout", "--quiet", "main"]);
    r.git(&["merge", "--quiet", "--no-ff", "--no-commit", "other"]);
    assert!(git::is_merging(&r.root()));
}

#[test]
fn stages_many_files_at_once() {
    let r = Repository::new();
    // More than fits in one command line on Windows.
    let folder = "a-long-folder-name".repeat(5);
    fs::create_dir(r.root().join(&folder)).unwrap();
    for i in 0..500 {
        r.write(&format!("{folder}/{i}"), "");
    }
    git::stage(&r.root(), &r.status().changes, &GO_ON).unwrap();
    assert_eq!(r.status().staged.len(), 500);
    git::unstage(&r.root(), &r.status().staged, &GO_ON).unwrap();
    assert_eq!((r.status().staged.len(), r.status().changes.len()), (0, 500));
    // Nothing must not mean everything.
    git::stage(&r.root(), &[], &GO_ON).unwrap();
    assert!(r.status().staged.is_empty());
}

#[test]
fn history_of_a_branch() {
    let r = Repository::new();
    assert!(r.history().is_empty(), "no commits yet");
    r.commit("a.txt", "a");
    r.git(&["tag", "v1"]);
    let title = "a \"title\"\twith tabs, and ünicode";
    r.git(&["commit", "--quiet", "--allow-empty", "--message", title, "--message", "More"]);
    // These settings of the user must not get in the way.
    r.git(&["config", "log.showSignature", "true"]);
    r.git(&["config", "color.ui", "always"]);
    r.git(&["config", "log.decorate", "short"]);
    let commits = r.history();
    assert_eq!(commits.len(), 2);
    assert_eq!((commits[0].title.as_str(), commits[0].author.as_str()), (title, "Test"));
    assert_eq!(commits[0].labels, [Label::Head("main".into())]);
    assert_eq!(commits[0].parents, [commits[1].id.clone()]);
    assert_eq!(commits[0].id, r.git(&["rev-parse", "HEAD"]).trim());
    assert_eq!(commits[1].labels, [Label::Tag("v1".into())]);
    assert_eq!(commits[1].graph, [('●', 0)]);
    r.git(&["checkout", "--quiet", "--detach"]);
    assert_eq!(r.history()[0].labels[0], Label::Head("HEAD".into()));
}

#[test]
fn history_knows_what_can_be_pulled() {
    let r = Repository::with_remote();
    let clone = r.clone();
    run(&clone, &["commit", "--quiet", "--allow-empty", "--message", "theirs"]);
    run(&clone, &["push", "--quiet"]);
    r.fetch().unwrap();
    r.commit("b.txt", "b");
    let commits = r.history();
    let mut titles: Vec<_> = commits.iter().map(|c| c.title.as_str()).collect();
    titles.sort();
    assert_eq!(titles, ["a.txt", "b.txt", "theirs"]);
    let theirs = commits.iter().find(|c| c.title == "theirs").unwrap();
    assert_eq!(theirs.labels, [Label::Remote("origin/main".into())]);
    assert_eq!(commits[2].graph.iter().map(|(c, _)| c).collect::<String>(), "●─╯");
    // Without the upstream's branch, only the own commits.
    r.git(&["branch", "--quiet", "--unset-upstream"]);
    assert_eq!(r.history().len(), 2);
}

#[test]
fn history_ends_after_200_commits() {
    let r = Repository::with_commit();
    let mut stream = String::from("reset refs/heads/main\nfrom refs/heads/main^0\n\n");
    for i in 0..250 {
        stream += &format!("commit refs/heads/main\ncommitter T <t@example.com> {i} +0000\n");
        stream += &format!("data 3\n{i:03}\n");
    }
    let file = r.dir.path().join("stream");
    fs::write(&file, stream).unwrap();
    let mut import = Command::new("git");
    import.args(["fast-import", "--quiet"]).current_dir(r.root());
    assert!(import.stdin(fs::File::open(&file).unwrap()).status().unwrap().success());
    let commits = r.history();
    assert_eq!((commits.len(), commits[0].title.as_str()), (200, "249"));
}

#[test]
fn shows_a_commit_with_its_changes() {
    let r = Repository::with_commit();
    r.git(&["config", "diff.external", "false"]);
    r.git(&["config", "format.pretty", "%Cred%h"]);
    r.git(&["config", "color.ui", "always"]);
    r.commit("ä b.txt", "new line\n");
    let shown = String::from_utf8(show(&r.root(), &r.history()[0].id, &GO_ON).unwrap()).unwrap();
    for text in ["commit ", "Author: Test", "ä b.txt | 1 +", "+new line"] {
        assert!(shown.contains(text), "{text}\n{shown}");
    }
    assert!(!shown.contains('\x1b'));
    assert!(show(&r.root(), "--output=x", &GO_ON).is_err() && !r.root().join("x").exists());
}

/// A clone without the contents of old files, whose settings name a program that leaves a mark.
#[cfg(unix)]
fn partial_clone(r: &Repository) -> (PathBuf, PathBuf) {
    r.commit("a.txt", "old\n");
    r.commit("a.txt", "new\n");
    r.git(&["push", "--quiet"]);
    run(&r.dir.path().join("remote"), &["config", "uploadpack.allowFilter", "true"]);
    let from = format!("file://{}", r.dir.path().join("remote").display());
    run(r.dir.path(), &["clone", "--quiet", "--filter=blob:none", &from, "partial"]);
    let (clone, mark) = (r.dir.path().join("partial"), r.dir.path().join("mark"));
    let ssh = r.dir.path().join("ssh.sh");
    fs::write(&ssh, format!("echo \"$@\" > '{}'; exit 1", mark.display())).unwrap();
    run(&clone, &["config", "core.sshCommand", &format!("sh '{}'", ssh.display())]);
    run(&clone, &["remote", "set-url", "origin", "ssh://example.invalid/x"]);
    (clone, mark)
}

#[cfg(unix)]
#[test]
fn looking_at_a_repository_never_uses_the_network() {
    let r = Repository::with_remote();
    let (clone, mark) = partial_clone(&r);
    // The folder's list of files is missing, so git would ask the server for it.
    let tree = run(&clone, &["rev-parse", "HEAD^{tree}"]);
    let pack = fs::read_dir(clone.join(".git/objects/pack")).unwrap();
    for file in pack.map(|f| f.unwrap().path()) {
        let _ = fs::remove_file(file);
    }
    let _ = fs::remove_file(clone.join(".git/objects").join(&tree[..2]).join(tree[2..].trim()));
    let commit = run(&r.root(), &["rev-parse", "HEAD"]);
    let object = PathBuf::from(&commit[..2]).join(commit[2..].trim());
    let to = clone.join(".git/objects").join(&object);
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::copy(r.root().join(".git/objects").join(&object), to).unwrap();
    let _ = git::status(&clone);
    assert!(!mark.exists(), "{}", fs::read_to_string(&mark).unwrap());
}

#[cfg(unix)]
#[test]
fn showing_old_changes_never_asks_questions() {
    let r = Repository::with_remote();
    let (clone, mark) = partial_clone(&r);
    let id = run(&clone, &["rev-parse", "HEAD~1"]);
    assert!(show(&clone, id.trim(), &GO_ON).is_err());
    // Here the user wants it, so git may ask the server, but not the user.
    assert!(fs::read_to_string(&mark).unwrap().contains("-o BatchMode=yes"));
}

#[cfg(unix)]
#[test]
fn a_slow_command_can_be_stopped() {
    let r = Repository::with_remote();
    let (clone, _) = partial_clone(&r);
    run(&clone, &["config", "core.sshCommand", "sleep 30;"]);
    let id = run(&clone, &["rev-parse", "HEAD~1"]);
    let (start, stop) = (std::time::Instant::now(), AtomicBool::new(false));
    std::thread::scope(|s| {
        let shown = s.spawn(|| show(&clone, id.trim(), &stop));
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!shown.is_finished());
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(shown.join().unwrap().is_err());
    });
    assert!(start.elapsed().as_secs() < 10);
}

#[test]
fn stages_with_one_command() {
    // Thousands of commands would take minutes on Windows. Each leaves a line in the trace.
    let r = Repository::new();
    for i in 0..200 {
        r.write(&format!("{i}"), "");
    }
    let hidden = r.status().changes;
    fs::remove_file(r.root().join("7")).unwrap();
    // One wrong name, and nothing is staged, not even the files before it.
    assert!(git::stage(&r.root(), &hidden, &GO_ON).is_err());
    assert!(r.status().staged.is_empty());
}

#[test]
fn respects_that_new_files_are_hidden() {
    let r = Repository::with_commit();
    r.write("new.txt", "");
    r.write("a.txt", "changed");
    r.git(&["config", "status.showUntrackedFiles", "no"]);
    assert_eq!(r.files(Section::Changes), ["M a.txt"]);
    // What isn't shown isn't committed, either.
    assert!(r.run(git::commit_commands(&r.root(), "all", true).unwrap()));
    assert_eq!(r.git(&["ls-files"]), "a.txt\n");
    for value in ["normal", "all"] {
        r.git(&["config", "status.showUntrackedFiles", value]);
        assert_eq!(r.files(Section::Changes), ["U new.txt"]);
    }
}

#[test]
fn a_diff_shows_names_as_they_are() {
    let r = Repository::with_commit();
    r.commit("日本.txt", "a\n");
    r.write("日本.txt", "b\n");
    let changes = r.status().changes;
    let diff = git::diff(&r.root(), &changes[0], Section::Changes, &GO_ON).unwrap();
    let diff = String::from_utf8(diff).unwrap();
    assert!(diff.contains("+++ b/日本.txt\n"), "{diff}");
}

#[test]
fn knows_the_commit_of_the_upstream() {
    let r = Repository::with_remote();
    let before = r.status();
    assert_eq!(before.upstream_oid, before.oid);
    // Someone replaces the latest commit.
    let clone = r.clone();
    run(&clone, &["commit", "--quiet", "--amend", "--message", "rewritten"]);
    run(&clone, &["push", "--quiet", "--force"]);
    r.fetch().unwrap();
    let first = r.status();
    run(&clone, &["commit", "--quiet", "--amend", "--message", "again"]);
    run(&clone, &["push", "--quiet", "--force"]);
    r.fetch().unwrap();
    let second = r.status();
    assert_eq!(first.upstream, second.upstream);
    assert_ne!(first.upstream_oid, second.upstream_oid);
    r.git(&["branch", "--quiet", "--unset-upstream"]);
    assert_eq!(r.status().upstream_oid, None);
}

#[test]
fn a_submodule_with_changes_only_inside() {
    let r = Repository::with_remote();
    let add = ["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", "../remote", "m"];
    r.git(&add);
    r.git(&["commit", "--quiet", "--message", "module"]);
    r.settings(&r.root().join("m"));
    r.write("m/a.txt", "changed\n");
    assert!(r.file(Section::Changes, "m").only_inside);
    r.write("m/new.txt", "new\n");
    assert!(r.file(Section::Changes, "m").only_inside);
    // With another commit, there is something to stage.
    run(&r.root().join("m"), &["commit", "--quiet", "--all", "--message", "inside"]);
    assert!(!r.file(Section::Changes, "m").only_inside);
    r.stage("m");
    assert!(!r.file(Section::Staged, "m").only_inside);
    assert!(r.file(Section::Changes, "m").only_inside, "the new file");
}

#[test]
fn unstaging_a_copy_leaves_the_original_staged() {
    let r = Repository::new();
    r.git(&["config", "status.renames", "copies"]);
    let text = "one\ntwo\nthree\nfour\nfive\n";
    r.commit("a.txt", text);
    r.write("a.txt", &format!("{text}six\n"));
    r.write("copy.txt", text);
    r.git(&["add", "--all"]);
    assert!(r.git(&["status", "--porcelain=v2"]).contains(" C100 "), "git sees a copy");
    assert_eq!(r.files(Section::Staged), ["M a.txt", "A copy.txt"]);
    r.unstage("copy.txt");
    assert_eq!(r.files(Section::Staged), ["M a.txt"]);
    assert_eq!(r.files(Section::Changes), ["U copy.txt"]);
}
