# TFM

**An old-school file manager in the modern terminal**

<p>
  <a href="https://github.com/pbeast/tfm/releases"><img src="https://img.shields.io/github/v/release/pbeast/tfm?color=7dcfff&label=release" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/macOS-Apple%20silicon%20%C2%B7%20Intel-5a5a5a" alt="macOS on Apple silicon and Intel">
  <img src="https://img.shields.io/badge/Windows-x64-5a5a5a" alt="Windows x64">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-28c840" alt="MIT licence"></a>
</p>

![TFM with two panels: three files selected in a project folder on the left, a backup folder on the right](docs/images/panels.svg)

If you have used Norton Commander, FAR or Midnight Commander, you already know how it works. If not, trust me, you will
figure it out in a second :-)

TFM shows two folders next to each other. Select files in one, press a key, and they are copied or moved to the other.
You see what you have and where it goes, with no long paths to type. The command line stays at the bottom of the screen,
so you can still run any command.

## Why use it

- **Copy and move without typing paths.** The other panel is the destination. Select ten files, press F5, and check the
  destination before you start.
- **Don't lose files by mistake.** Before replacing a file, TFM asks. If a copy is interrupted, the file that was already
  there stays intact. Deleted files go to the Trash, or to the
  Recycle Bin on Windows.
- **See what's in a file without opening it.** Press Ctrl+Q, and the other panel shows the file under the cursor: text,
  code in colour, formatted Markdown or a picture, also from an SVG file. For a folder, it shows the total size.
- **Use ZIP files like folders.** Press Enter on one to look inside, and copy files in or out. You can also create ZIP
  files, with a password if you like.
- **Work with files on a server.** Open an SFTP server in one panel and copy between it and your computer. Your existing
  ssh settings and keys work.
- **Commit without leaving.** In a Git repository, the command line shows the branch and what has changed. Press Shift+F2
  to see the changed files, commit, pull and push, and to look at open pull requests and the history.
- **Keep working during a long copy.** Press Enter to hide the progress window, and go on using TFM while the copy runs.
  Ctrl+B brings it back.

You can also save favorite folders, use the mouse, and choose from 18 colour themes.

![TFM showing a rendered Markdown file in the other panel](docs/images/preview.svg)

![TFM with the Git panel on the right: a commit message, changed files, open pull requests and the history with its graph](docs/images/git.svg)

## Install

**macOS**, with [Homebrew](https://brew.sh):

```sh
brew install pbeast/tap/tfm
```

**Windows**, with [Scoop](https://scoop.sh):

```sh
scoop bucket add pbeast https://github.com/pbeast/scoop-bucket
scoop install pbeast/tfm
```

Or build it with [Rust](https://rustup.rs): `cargo install --git https://github.com/pbeast/tfm tfm`

Then start it with `tfm`, or with the folders to show: `tfm ~/Downloads ~/Documents`

## Keys

You don't have to remember them: **F1** (or Ctrl+P) finds any command by name and shows its keys. If your keyboard
has no easy F-keys, use the ones in the second column.

| Main key | Or | What it does |
|----------|----|--------------|
| Tab | | Go to the other panel |
| Enter | | Open the folder, file or ZIP file |
| Space | Ctrl+T | Select |
| F1 | Ctrl+P | Palette: find and run any command |
| F2 | Ctrl+Z | Places: favorite folders and volumes |
| Shift+F2 | Ctrl+G | Git panel |
| F3 | Ctrl+V | View |
| F4 | Ctrl+E | Edit in `$EDITOR` |
| F5 | Ctrl+C | Copy |
| Shift+F5 | | Create a symbolic link |
| F6 | Ctrl+X | Move or rename |
| F7 | Ctrl+K | Make a folder |
| F8 | Ctrl+D | Move to the Trash (Windows: Recycle Bin) |
| Ctrl+Q | | Preview in the other panel |
| Shift+F9 | | Settings: the theme |
| F10 | `exit` | Quit |

### More keys

F1 lists the keys of all commands. These are the ones it doesn't show.

- **Panels:** Enter on a ZIP file goes inside; the command `open name.zip` opens it in its application instead. With the
  preview open, Tab goes there and back, to scroll it.
- **Selecting:** Shift+↑/↓ also selects. Space does it only while the command line is empty.
- **Dialogs:** Tab and Shift+Tab go through the fields, options and buttons, and ←/→ from button to button. Enter or
  Space presses a button. Enter in a field means OK, and Esc cancels. While TFM waits, for example for a server, only
  Esc and Space cancel.
- **Selecting by mask** (Ctrl+A): masks look like `*.jpg,*.png|draft*`, where exclusions come after the `|`. "Mode"
  switches to deselecting and inverting with ←/→, and Ctrl+F includes folders.
- **Creating links** (Shift+F5): the link has the full path of the file or folder. Ctrl+T switches to a relative path,
  which keeps working when the link and the file are moved together.
- **Git panel** (Shift+F2): Tab goes to the file panel and back. ← and → go between the buttons, and from one list to the
  next. Space stages or unstages a file or folder. Enter shows the changes of a file or commit, folds a folder, or opens a
  pull request in the browser. F9 switches between a tree and a list of the files, and Ctrl+R refreshes everything. If Git
  takes long, Esc stops it.
- **Quick find:** Ctrl+S, or Alt and a letter. Then Ctrl+S goes to the next match and Ctrl+P to the previous one.
- **Places** (F2): `+` adds the panel's folder to the favorites, F6 renames a favorite, F8 removes it, and Shift+↑/↓ moves
  it. The first nine have the keys 1 to 9. `0` opens the SFTP servers: there, Enter connects, `+` adds a server, `-`
  disconnects, F4 changes or saves one, and F8 removes it.
- **Command line:** Enter runs the command. `cd sftp://name/folder` opens a folder on a server, and `cd ~` comes back.
- **Viewer** (F3): F2 or `w` wraps lines, F4 or `h` shows bytes, F5 or `r` switches between source and rendered view of
  Markdown and SVG files, F7 or `/` searches, `n` or Shift+F7 finds the next match, `N` or
  Alt+F7 the previous one, and Esc or `q` closes it.
- **Mouse:** click to move, double-click to open, right-click to select, and drag with the right button to select several.
  The F-keys, dialog buttons and the sort order in a panel's corner can be clicked. To select text, hold Shift, Option
  or Fn, depending on the terminal.
- **In some terminals**, Ctrl+I is the same as Tab, and Ctrl+Enter the same as Enter. Use Alt+Enter for Properties, and
  Ctrl+J and Ctrl+F to insert the name and the path.

## Good to know

### macOS

- **If TFM can't read a folder**, such as Desktop, Documents or the Trash, give your terminal app Full Disk Access in
  System Settings > Privacy & Security.

### Windows

- **To create links**, turn on Developer Mode in the Settings of Windows, or start your terminal with "Run as
  administrator".

### ZIP files

- **To create one**, copy (F5) or move (F6) and turn on "Create a ZIP file" with Ctrl+T.
- **A password** encrypts the files with AES-256, which some apps can't open. Ctrl+E switches to Legacy, which almost
  every app opens, but which is easy to crack. File names stay visible either way.
- **Finder tags** and other extended attributes are kept on macOS, the same way as Finder does it. On other systems, a
  ZIP file with such files has a folder `__MACOSX`, which can be ignored. TFM leaves out where a file was downloaded.
- **Deleting inside a ZIP file is permanent.**

### Servers (SFTP)

- **To connect**, press F2 and then `0` for the list of servers. It has the hosts of `~/.ssh/config`, which TFM never
  changes, and those you add. Or type `cd sftp://name/folder`.
- **TFM uses the `ssh` of your system.** On Windows, you may have to [install it first](docs/windows-sftp.md).
- **Unknown servers:** TFM shows the server's fingerprint and asks before it connects. A jump host is the exception: if
  your `~/.ssh/config` has `StrictHostKeyChecking no` for it, `ssh` accepts its key without asking.
- **Links** can be created if both panels are on the same server.
- **Deleting on a server is permanent.** Editing files and running commands don't work there yet.
- **Passwords** are saved only if you ask for it, in the Keychain or Windows Credential Manager. After an update of TFM,
  macOS may ask again for access to them: choose Always Allow.

### Git

- **TFM uses the `git` of your system**, with your settings, hooks and passwords. It must be installed.
- **The command line** shows the branch, then `↑` commits to push, `↓` commits to pull, `●` changed files and `!`
  conflicts.
- **To commit**, stage files with Space, type a message and press Enter. If nothing is staged, TFM offers to commit
  everything. Without a message, your editor opens for one.
- **Open pull requests** on GitHub need [`gh`](https://cli.github.com), signed in with `gh auth login`.
- **While the panel is open**, TFM asks GitHub for pull requests every minute, and the server for new commits every 5
  minutes. It asks for commits only in repositories where you have used the panel, because the settings of an unknown
  repository could start programs. This never changes your files.
- **For anything else**, such as switching branches or discarding changes, use the command line.
- **On servers and in ZIP files**, Git isn't available.

### Settings and pictures

- **Settings** are in `~/.config/tfm/config.toml`, or `%APPDATA%\tfm\config.toml` on Windows.
- **New versions:** at every start, and every few hours while it is open, TFM asks GitHub whether there is one, and
  tells you. It sends nothing about you or your files. You can turn this off with Shift+F9. To update, press F1 and
  choose "Update TFM".
- **Pictures** need a terminal that can show them, such as Ghostty, iTerm2, kitty or WezTerm.
  In others, SVG files are shown as source.

## Licence

[MIT](LICENSE). The colours of the themes are those published by their projects, mostly as collected in
[iTerm2-Color-Schemes](https://github.com/mbadolato/iTerm2-Color-Schemes) (MIT licence).
