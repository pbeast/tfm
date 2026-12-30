# tfm

**A two-panel file manager for your terminal, in the spirit of FAR and Norton Commander.**

<p>
  <a href="https://github.com/pbeast/tfm/releases"><img src="https://img.shields.io/github/v/release/pbeast/tfm?color=7dcfff&label=release" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/macOS-Apple%20silicon%20%C2%B7%20Intel-5a5a5a" alt="macOS on Apple silicon and Intel">
  <img src="https://img.shields.io/badge/Windows-early-ffa62b" alt="Windows support is early">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-28c840" alt="MIT licence"></a>
</p>

![tfm with two panels: three files selected in a project folder on the left, a backup folder on the right](docs/images/panels.svg)

See two folders side by side, and copy, move, view and pack files between them without leaving the keyboard or the
command line.

## Install

**macOS**, with [Homebrew](https://brew.sh):

```sh
brew install pbeast/tap/tfm
```

**Windows**, with [Scoop](https://scoop.sh). Support is early: there is no Recycle Bin yet, so tfm can only delete
permanently there.

```sh
scoop bucket add pbeast https://github.com/pbeast/scoop-bucket
scoop install pbeast/tfm
```

Or build it with [Rust](https://rustup.rs): `cargo install --git https://github.com/pbeast/tfm tfm`

Then start it with `tfm`, or with the folders to show: `tfm ~/Downloads ~/Documents`

## What it does

- **Works in the background.** Copies and moves show their progress and can be cancelled, while you carry on.
- **Is careful with your files.** Nothing is overwritten or permanently deleted without asking, and an interrupted copy
  leaves the existing file as it was. On macOS, F8 moves to the Trash, and copies keep tags, dates and permissions.
- **Previews in the other panel.** Rendered Markdown, code with colours, pictures, certificates and folder sizes.
- **Opens ZIP files like folders.** Look inside, copy in and out, rename and delete, and create new ones, with a password
  if you like.
- **Opens SFTP servers in a panel.** Copy, move and view files there, with your own ssh configuration and keys.
- **Keeps the command line at hand.** Just type: commands run in the folder of the active panel.
- **Remembers your places.** Favorite folders and volumes are one key away.
- **Looks the way you want.** It uses your terminal's colours, or one of 18 themes, from Catppuccin to Norton Commander.
- **Has a mouse mode too.** Click, double click, scroll, and drag to select.

![tfm showing a rendered Markdown file in the other panel](docs/images/preview.svg)

## The keys to start with

| Key | Or | What it does |
|-----|----|--------------|
| Tab | | Go to the other panel |
| Enter | | Open the folder, file or ZIP file |
| Space | Ctrl+T | Select |
| F1 | Ctrl+P | Palette: find and run any command |
| Ctrl+G | | Show all keys |
| F2 | Ctrl+Z | Places: favorite folders and volumes |
| F3 | Ctrl+V | View |
| F4 | Ctrl+E | Edit in `$EDITOR` |
| F5 | Ctrl+C | Copy |
| F6 | Ctrl+X | Move or rename |
| F7 | Ctrl+K | Make a folder |
| F8 | Ctrl+D | Move to the Trash |
| Ctrl+Q | | Preview in the other panel |
| Shift+F9 | | Settings: the theme |
| F10 | `exit` | Quit |

## Good to know

- **Folders that can't be read on macOS**, such as Desktop, Documents or the Trash: give your terminal app Full Disk
  Access in System Settings > Privacy & Security.
- **Pictures** need a terminal that can show them, such as Ghostty, iTerm2, kitty or WezTerm.
- **To create a ZIP file**, copy (F5) or move (F6) and turn on "Create a ZIP file" with Ctrl+T. A password encrypts the
  files with AES-256, which some apps can't open. Ctrl+E switches to Legacy, which almost every app opens, but which is
  easy to crack. File names stay visible either way.
- **ZIP files don't keep Finder tags** and other extended attributes, so moving files into one loses them. Deleting
  inside a ZIP file is permanent.
- **SFTP servers:** press F2 and then `0` for the list. It has the hosts of `~/.ssh/config`, which tfm never changes, and
  those you add. Or type `cd sftp://name/folder`. tfm uses the `ssh` of your system; on Windows, you may have to
  [install it first](docs/windows-sftp.md).
- **On a server, deleting is permanent.** Editing files and running commands don't work there yet.
- **Passwords** of servers are saved only if you ask for it, in the Keychain or Windows Credential Manager. After an
  update of tfm, macOS may ask again for access to them: choose Always Allow.
- **Settings** are in `~/.config/tfm/config.toml`, or `%APPDATA%\tfm\config.toml` on Windows.

## Licence

[MIT](LICENSE). The colours of the themes are those published by their projects, mostly as collected in
[iTerm2-Color-Schemes](https://github.com/mbadolato/iTerm2-Color-Schemes) (MIT licence).
