# tfm

Terminal File Manager: a two-panel file manager for macOS in the spirit of FAR.

```
cargo install --path crates/tfm
tfm [LEFT FOLDER] [RIGHT FOLDER]
```

Press **F1** (or **Ctrl+G**) for the keys. Every F-key action also has a Ctrl+letter shortcut, such as Ctrl+C for
copy (F5). While Shift is held, the bottom line shows what the F-keys do with it.

**Ctrl+Q** previews the current file or folder in the other panel. Pictures need a terminal that can
show them, such as Ghostty, iTerm2, kitty or WezTerm.

Markdown is shown rendered, in the preview and in the viewer (F3). **Ctrl+]** switches to its source and back; in the
viewer F5 or R does the same.

**Ctrl+I** (or **Alt+Enter**) opens Finder's Get Info window for the current file or folder. In terminals that can't tell
Ctrl+I from Tab, use Alt+Enter.

**F2** (or **Ctrl+Z**) opens Places: your favorite folders and the volumes. There `+` adds the panel's folder to the
favorites, F6 renames a favorite, F8 removes it from the list and Shift+↑/↓ moves it. The first nine open with 1 to 9.

**Space** selects the current file or folder and moves to the next one, as long as the command line is empty.

**ZIP files:** Enter goes inside, where viewing (F3), the preview, selecting, copying (F5), moving (F6), renaming
(Shift+F6) and making folders (F7) work as in a folder. F8 deletes permanently there, because a ZIP file has no Trash. To
edit a file (F4), copy it out first. A protected archive asks for its password, and files added to it get the same one. To open one in its application instead, type `open name.zip`.

To create a ZIP file, copy (F5) or move (F6) and turn on "Create a ZIP file" with **Ctrl+T**. A destination ending in
`.zip` is the new file; in any other folder it is called `Archive.zip`. Moving deletes the originals once the ZIP file is
complete. With a password the files are encrypted with AES-256, which some apps can't open, such as macOS's `unzip`.
**Ctrl+E** switches to Legacy, which almost every app opens, but which is easy to crack. File names stay visible either way, and with
AES-256 also where links lead.
Finder tags and other extended attributes aren't kept, so moving into a ZIP file loses them.
If the ZIP file exists, tfm asks whether to add to it or overwrite it.

Every change writes the whole ZIP file anew and then replaces the old one, so it needs that much free space, and a large
one takes a moment. Until then the old one stays as it was, also if you cancel.

**Shift+F9** (or **Ctrl+L**, then T) opens the settings, to choose a colour theme. Light: Catppuccin Latte,
Solarized Light. Dark: Ayu Dark, Catppuccin Macchiato and Mocha, Dracula, Everforest Dark, GitHub Dark, Gruvbox Dark,
Kanagawa, Monokai, Night Owl, Nord, One Dark, Rose Pine, Solarized Dark, Tokyo Night. And blue: Norton Commander.
By default tfm uses the terminal's own colours, and so its theme. The
choice is saved in `~/.config/tfm/config.toml` (`%APPDATA%\tfm\config.toml` on Windows).

With the mouse, right click selects a file, dragging with the right button selects several, and double click opens a file or folder.

If folders such as Desktop, Documents or the Trash can't be read, give your terminal app Full Disk Access in
System Settings > Privacy & Security.

The colours of the themes are those published by their projects, mostly as collected in
[iTerm2-Color-Schemes](https://github.com/mbadolato/iTerm2-Color-Schemes) (MIT licence).

See [docs/design.md](docs/design.md) for the design. Windows builds, but isn't supported yet.
