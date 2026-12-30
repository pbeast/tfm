# tfm design

tfm (Terminal File Manager) is a two-panel terminal file manager in the spirit of FAR, with a cleaner look.
It targets macOS first; Windows support comes later.

## Goals for v1

- Two panels, sorting, hidden files, selection, masks, quick find.
- View, edit, copy, move/rename, make folder, Trash, permanent delete.
- Copying in the background with progress, cancel, and overwrite/skip/rename prompts.
- Never lose data silently: nothing is overwritten or permanently deleted without an explicit answer.

Not in v1: plugins, Windows Recycle Bin.
After v1: extended Git support, file previews, fuzzy search, remote files.

## Structure

| Part | Contents |
|------|----------|
| `crates/tfm-core` | Panels, masks, file operations, viewer model, themes, configuration file. No terminal code. |
| `crates/tfm-core/src/platform` | The `Platform` trait and one implementation per system. All OS-specific file code is here. |
| `crates/tfm-core/src/files.rs` | `Files`: reading files wherever they are. Finds the `Source` of a path: the disk or an archive. |
| `crates/tfm-core/src/pack.rs` | `Packer`: writes ZIP files. `ops/packing.rs` copies and moves into them, and `ops/change.rs` changes existing ones. |
| `crates/tfm` | The `tfm` program: ratatui + crossterm drawing, keys, dialogs, running commands. |

Approaches considered: one crate with modules (simpler, but nothing stops UI code leaking into file operations);
an async runtime (no benefit, since file calls block anyway). Chosen: two crates, and one thread per operation.

## Keys

FAR's F-keys, with typing always going to the command line. Every F-key action also has one direct Ctrl+letter
shortcut, for when macOS or the terminal takes the F-keys. Ctrl+digit isn't used, because traditional terminals can't
send it. There is no prefix key: a single `Esc` clears the command line, as in FAR.

| Key | Second shortcut | Action |
|-----|-----------------|--------|
| F1 | Ctrl+G | Help |
| F2 | Ctrl+Z | Places: choose a favorite folder or a volume for the active panel |
| Alt+F1, Alt+F2 | | Places for the left, right panel |
| F3 | Ctrl+V | View |
| F4 | Ctrl+E | Edit in `$EDITOR` |
| F5 | Ctrl+C | Copy; in the dialog Ctrl+T creates a ZIP file and Ctrl+E changes its encryption |
| F6 | Ctrl+X | Move/rename; the same dialog |
| Shift+F6 | Ctrl+R | Rename in place |
| F7 | Ctrl+K | Make folder |
| F8 | Ctrl+D | Move to Trash; in a ZIP file, delete permanently |
| Shift+F8 | Ctrl+W | Delete permanently |
| F9 | Ctrl+L | Sort menu |
| Shift+F9 | Ctrl+L, then t | Settings |
| F10 | `exit` on the command line | Quit |
| Ctrl+Q | | Preview in the other panel, as in FAR |
| Ctrl+] | F5 or R in the viewer | Source or rendered view of Markdown |
| Ctrl+F3…Ctrl+F7 | Ctrl+L, then n/e/m/s/u | Sort by name, extension, modified, size, unsorted |
| Ins, Shift+↑/↓ | Ctrl+T, or Space when the command line is empty | Select |
| Ctrl+A | | Select by mask; in the dialog Tab switches to deselect and invert, and Ctrl+F includes folders |
| Alt+letter | Ctrl+S | Quick find; then Ctrl+S next, Ctrl+P previous |
| Ctrl+H | | Hidden files |
| Ctrl+I | Alt+Enter | Properties: Finder's Get Info window |

Also from FAR: Tab, Ctrl+U (swap), Ctrl+O (output), Ctrl+J and Ctrl+F (insert name, full path), Ctrl+Y (clear line).
Different from FAR: Ctrl+P and Ctrl+N browse the command history, as in the shell. Ctrl+B shows background operations.

Ctrl+I and Tab are the same byte in traditional terminals. tfm turns on the kitty keyboard protocol, which tells them
apart; terminals without it treat Ctrl+I as Tab, so Alt+Enter (Properties in Windows Explorer) does the same. Get Info is
opened through Finder's "Show Info" service, because AppleScript would need the user's permission to control Finder. On
Windows the properties window is still to be done.

While Shift is held, the bottom line shows what the F-keys do with it; keys without such an action are dimmed. Terminals
report Shift alone only in a mode of the kitty protocol in which characters composed with Option or dead keys get lost,
so tfm asks macOS or Windows instead, 25 times a second while its window has the focus. That is the computer's own
keyboard, so it doesn't work in SSH sessions; the keys themselves do.

Mouse: a click activates the panel and moves the cursor, a right click selects or deselects (dragging continues that
over more entries, and scrolls past the edge), a double click opens as Enter does (whatever is on the command line),
and the wheel scrolls like the arrow keys. The F-keys in the bottom line, dialog buttons and the keys named in dialogs
can be clicked, which does the same as pressing the key. A click on the sort order in a panel's bottom-right corner
activates that panel and opens the sort menu. A second click at the same place within half a second doesn't
press a button, so that a double click can't answer the next question as well. tfm asks for clicks and the wheel, and
for movement only while a button is held, and turns reporting off while a command or editor runs.

The Places menu lists the user's favorite folders and then the volumes that Finder shows, with free space, from
`getfsstat` without waiting. It doesn't check whether favorites exist, so a file server that doesn't respond can't hang
the menu; opening a missing one shows the error and keeps it. Favorites have the user's order and the keys 1 to 9, and
volumes have letters, so that adding a favorite changes no other key. In the menu `+` adds the panel's folder, F6 (Ctrl+X)
renames a favorite, F8 (Ctrl+D) removes it from the list and Shift+↑/↓ moves it. Choosing a place activates that panel.

The preview takes the place of the other panel and follows the cursor. It shows text with syntax highlighting (the
first 256 KB), and for folders the total size and the number of files and folders inside; on `..` that is the panel's own
folder. Tab, a click or the wheel moves between the panel and the preview, to scroll it. A preview is prepared on its
own thread, which stops as soon as the cursor moves on. Counting doesn't follow links or enter other volumes, and
nothing is downloaded from the cloud for a preview. Highlighting uses syntect with bat's languages (the `two-face`
crate) and the terminal's own colours. The viewer highlights the first 4 MB of a file, from the top and in the
background, because the colours of a line depend on everything before it; the rest is shown without colours. Certificates, requests, revocation lists and
keys (PEM, DER, PKCS #7) are described instead of shown: names, dates, key, fingerprint. That says nothing about whether
a certificate can be trusted. A private key is never shown, only its kind. Images (BMP, GIF, ICO, JPEG, PNG, TIFF, WebP) are shown with the
terminal's own protocol: Kitty, iTerm2 or Sixel, through `ratatui-image`. tfm asks the terminal what it supports when the
preview is first opened. Other terminals get the format and dimensions as text; there is deliberately no picture made of
coloured blocks. A dialog hides the picture, since the two can't overlap. While the preview is open, copying still goes to the folder of the covered panel.

Markdown is shown rendered, in the preview and the viewer; one switch changes both, until tfm quits. `pulldown-cmark`
parses it and says where everything is in the file, so that switching keeps the place. tfm does the layout: tables that
are too wide get narrower columns, and links and pictures are shown as text, so nothing is loaded. Search in the
rendered view looks through the text as shown. The viewer renders files up to 4 MB. Another file type needs only a
function that turns its text into blocks, and a line in `renderer` in `render.rs`. Terminals without the kitty protocol
send Ctrl+] as Ctrl+5, so both work; the word in the preview's border can be clicked as well.

There is no reread key. tfm checks the panels every second for added, removed and changed files, and less often when a
folder is so large or slow that checking takes noticeable time.

Masks use `*` and `?`, are separated by `,` or `;`, and exclude after `|`: `*.rs,*.toml|test*`.

## Colours and themes

tfm draws only with the 16 colours of the terminal's palette and its normal text and background, so by default it follows
the terminal's own theme, whichever terminal that is. Folders are blue, executable files green, links magenta, broken
links red, special files cyan and hidden entries grey.

A theme is a terminal colour scheme: the same 16 colours, text and background, in a TOML file in
`crates/tfm-core/themes`. `paint.rs` replaces the colours after everything is drawn, so nothing else knows about themes,
and syntax highlighting follows them as well. To add a theme, add its file to the list in `theme.rs`. Colours that would be
unreadable are corrected: a grey too close to the background, and the text on the cursor and other coloured backgrounds.
A theme can also give the command line, the F-keys
and dialogs colours of their own, as Norton Commander needs: grey dialogs over blue panels. With a theme tfm draws the text cursor itself, because the terminal's could be invisible. It never changes the terminal's
own colours. Terminals that don't announce 24-bit colour in `COLORTERM` get the nearest of 256 colours.

Whether a file is executable comes from its permission (on Windows, its extension), which reading the folder gives anyway.
Volumes that can't store the permission and report it for every file (FAT, exFAT, NTFS, SMB, WebDAV) show no executables.
This is only for the colour; Enter also looks into the file.

The settings are in `config.toml`, in `$XDG_CONFIG_HOME/tfm` or `~/.config/tfm`, or `%APPDATA%\tfm` on Windows. Saving
keeps comments and settings that tfm doesn't know. A file with a mistake is reported, not used, and never overwritten.
Favorites are a list, read again whenever the menu opens and before each change, because another tfm may have changed
them. Without the list, Home is the only favorite; an empty list stays empty. They can also be written as
`[[favorites]]` tables. Comments stay with their favorite when it moves, and go when it is removed.

```toml
favorites = [
  { name = "Home", path = "~" },
  { name = "tfm", path = "~/Work/tfm" },
]
```

## Commands

There is no live shell. A command leaves the alternate screen, runs as `$SHELL -c` in the active panel's folder
with the real terminal, and waits for a key. The terminal's normal screen keeps the output, so Ctrl+O only has to
switch back to it. `cd` is handled by tfm itself, since a child process can't change the panel's folder.
Shell aliases aren't available, because the shell isn't interactive.

## File operations

Each operation runs on its own thread. The UI reads a shared progress record; questions (conflict, error) go over a
channel and the worker waits for the reply. A question from a background operation is announced in the status
line and never takes the keyboard, so a key typed for the command line can't answer it.

- Files are copied to a temporary name in the destination folder and then renamed into place. Cancelling or failing
  leaves an existing destination file untouched.
- The final rename refuses to replace a file that appeared in the meantime, unless overwriting was chosen.
- Folders merge; conflicts are asked per file. A file never replaces a folder, or the reverse.
- Symbolic links are copied as links and never followed when deleting.
- Moves use rename, and fall back to copy and delete between volumes. A source is deleted only after its copy
  is complete.
- Copying a file onto itself or a folder into itself is refused.

## Archives

A place inside a ZIP file is an ordinary path (`photos.zip/2024/a.jpg`): nothing on a disk can be below a file, so it can't
mean anything else, and favorites and `cd` work with it. Panels, the preview and copying read through `Files`, which
asks the `Source` that has the path. A remote server would be another source. Sources only read; a ZIP file is
written by operations of their own, because an archive is written in one go. Only names ending in `.zip` count, so documents that are ZIP files inside, such
as `.docx`, open in their applications.

- The list of an archive is read on a thread, and again when the file changes. Archives that no panel is in are closed,
  so that their volume can be ejected.
- F3 and Enter unpack one file to a temporary folder, with progress and cancel. A copy opened in an application is
  read-only, because changes wouldn't get back into the archive, and is removed when tfm quits.
- Nothing inside an archive is trusted. Names with `..` are left out, and the user is told how many. A link that would lead
  out of what is being copied is an error to skip. A file that unpacks to more than the archive says is stopped.
- What is copied out gets the archive's `com.apple.quarantine` mark, so that Gatekeeper checks it as usual. Enter
  doesn't run programs inside an archive.
- A password is checked by unpacking the smallest protected file, because the old ZIP encryption accepts one wrong
  password in 256. Passwords stay in memory until tfm quits.
- Dates are shown in the ZIP format's local time, to two seconds; copies get the exact time if the archive has it.
- Not yet: editing a file in an archive (F4), archives in archives, and Finder tags, which macOS keeps in `__MACOSX`.

Creating a ZIP file is an option of copying and moving:

- It is written to a temporary name, flushed to the disk and then renamed. An existing file is replaced only after asking,
  and stays untouched when cancelled. If everything was skipped, no file is created.
- A move deletes the sources only after that, permanently, and only what is completely in the archive. A file whose size
  or date changed since it was packed stays, and so do folders that something stayed in.
- The `zip` crate can't go on after a failed write, and may even drop the entry before it. So `Packer` hides failed writes
  from it: they are tried again, for example once there is space on the disk, or the archive is given up. In the end the
  list of the finished archive is compared with what was packed, before anything is deleted.
- Errors of the archive itself are always shown, also after "Skip all".
- The archive can't be inside a folder that goes into it, or replace something that goes into it.
- Dates are stored in local time and, exact to the second, in UTC. Permissions are kept, and links as links; tfm itself
  doesn't copy a link out again if it leads outside of what is copied. Extended attributes, such as Finder tags, are not kept.
- Names with a backslash are refused, because many programs read it as a folder.
- AES-256 is the default. Legacy (ZipCrypto) is offered because macOS's `unzip` and `ditto` refuse AES. Archive Utility opens AES files, but not with an encrypted link in them, so links are stored unencrypted there. It is in an
  unstable module of the `zip` crate, so that version is fixed.
- What is packed from inside a downloaded archive gets its quarantine mark, as when copying out.

Changing an existing one (`Change`):

- One operation writes the archive once. New entries go to a temporary file next to it right away; what happens to the old
  ones is remembered. At the end the old entries that stay are copied as they are stored, without unpacking them or
  needing the password, also those that tfm can't read or doesn't show. Then the new file replaces the old one.
- New entries come first in the file. So questions are asked before the long part, and an entry is only replaced once its
  new version is complete.
- If the archive changed since the operation began, the operation stops and leaves it. Two operations of tfm can't change
  one archive at the same time.
- Moving out removes from the archive, at the end, only what was copied completely. Moving within it only changes names.
- New files in a protected archive get its password and its method (AES-256 if any entry uses AES).
- The new file gets the permissions and extended attributes of the old one. A link to an archive stays, and its target
  changes. A locked or read-only archive isn't changed, nor one with something before it, such as a self-extracting one.
- A folder that loses its last item gets an entry of its own, so that it stays, as on a disk.

Approaches considered: unpacking everything to a temporary folder (slow for large archives, and no help for remote
files); mounting the archive as a volume (needs a system extension on macOS). For creating: ZIP files that are writable like
folders (every file could rewrite the whole archive); macOS's `ditto` or `zip` (no AES, nothing for Windows). For changing: writing
into the existing file (fast, but a crash can destroy it, and deleting frees no space).

## macOS

- `copyfile(3)` with `COPYFILE_CLONE`: an APFS clone when possible, otherwise a normal copy with progress. Both keep
  extended attributes, Finder tags, ACLs, and dates.
- Trash calls `NSFileManager trashItemAtURL:` through `objc2-foundation`; the `trash` crate is unmaintained.
  If a volume has no Trash, tfm says so and never deletes permanently instead.
- "Operation not permitted" is explained: a locked file, or missing Full Disk Access with the steps to grant it.

## Windows

The code builds and its tests run on Windows in CI, using the standard library's copy. Trash reports that
it isn't supported yet.

## Testing

Unit tests in the core against temporary folders, key and drawing tests against ratatui's test backend, and CI on
macOS and Windows (format, clippy, tests).
