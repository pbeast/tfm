# tfm

Terminal File Manager: a two-panel file manager for macOS in the spirit of FAR.

```
cargo install --path crates/tfm
tfm [LEFT FOLDER] [RIGHT FOLDER]
```

Press **F1** (or **Ctrl+G**) for the keys. Every F-key action also has a Ctrl+letter shortcut, such as Ctrl+C for
copy (F5).

**Ctrl+Q** previews the current file or folder in the other panel. Pictures need a terminal that can
show them, such as Ghostty, iTerm2, kitty or WezTerm.

Markdown is shown rendered, in the preview and in the viewer (F3). **Ctrl+]** switches to its source and back; in the
viewer F5 or R does the same.

**Ctrl+I** (or **Alt+Enter**) opens Finder's Get Info window for the current file or folder. In terminals that can't tell
Ctrl+I from Tab, use Alt+Enter.

**Space** selects the current file or folder and moves to the next one, as long as the command line is empty.

With the mouse, right click selects a file, dragging with the right button selects several, and double click opens a file or folder.

If folders such as Desktop, Documents or the Trash can't be read, give your terminal app Full Disk Access in
System Settings > Privacy & Security.

See [docs/design.md](docs/design.md) for the design. Windows builds, but isn't supported yet.
