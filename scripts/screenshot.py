"""Renders the screenshots of the README, docs/images/*.svg, from a release build of tfm.

    cargo build --release && python3 scripts/screenshot.py

Runs tfm on made-up files in tmux, with its own configuration, and turns what tmux captures into SVG. Needs tmux.
"""

import html
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
IMAGES = ROOT / "docs" / "images"
DEMO = Path("/tmp/projects")  # A short path, because the panels show it.
COLUMNS, ROWS = 110, 28
CELL_WIDTH, CELL_HEIGHT, FONT_SIZE, MARGIN, BAR = 8.4, 18, 14, 14, 30
BACKGROUND, FOREGROUND = "#1a1b26", "#c0caf5"
FONTS = "ui-monospace, 'SF Mono', Menlo, 'Cascadia Mono', Consolas, 'DejaVu Sans Mono', monospace"

README = """# Website

A small **static site**, built with one script.

## Commands

| Command | What it does |
|---------|--------------|
| `make build` | Writes the pages to `public` |
| `make serve` | Shows them on port 8000 |

## Before a release

- [x] Check the links
- [ ] Shrink the photos
- [ ] Write the *changelog*

```rust
fn main() {
    println!("Hello from the website");
}
```
"""
FILES = {
    "website/README.md": README,
    "website/Makefile": "build:\n\t./build.sh\n",
    "website/config.toml": 'title = "Website"\n' * 20,
    "website/index.html": "<h1>Hello</h1>\n" * 300,
    "website/style.css": "body { margin: 0 }\n" * 240,
    "website/app.js": "console.log('hello')\n" * 900,
    "website/photos.zip": "x" * 1_840_000,
    "website/fonts/a": "", "website/pages/a": "", "website/public/a": "",
    "backup/2026-11/a": "", "backup/2026-12/a": "",
    "backup/notes.txt": "x" * 2_310,
    "backup/website-1.0.zip": "x" * 4_200_000,
    "backup/website-1.1.zip": "x" * 4_650_000,
}
SCRIPTS = {"website/build.sh": "#!/bin/sh\n"}
# Without the settings of whoever runs this.
GIT_SETTINGS = {"GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1"}
SHOTS = {
    "panels": ["Down"] * 4 + ["C-t"] * 3,
    "preview": ["M-r", "Escape", "C-q"],
    "git": ["C-g", "Give the gallery more room", *["Down"] * 5],
}
# What `gh` would say: number, address, draft, checks and title.
PULLS = """\
14\thttps://github.com/example/website/pull/14\tfalse\trunning\tAdd a photo gallery
12\thttps://github.com/example/website/pull/12\tfalse\tpassed\tShrink the photos
9\thttps://github.com/example/website/pull/9\ttrue\tfailed\tTry a dark theme
"""


def make_files() -> None:
    for name, text in (FILES | SCRIPTS).items():
        path = DEMO / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    for name in SCRIPTS:
        (DEMO / name).chmod(0o755)
    for i, path in enumerate(sorted(DEMO.rglob("*"), reverse=True)):
        date = time.mktime((2026, 12, 1 + i % 27, 9 + i % 9, (i * 7) % 60, 0, 0, 0, -1))
        os.utime(path, (date, date))


def make_repository(home: str) -> None:
    """A made-up history and changes for the Git panel. Its server is a folder, and `gh` a script."""
    site, server = DEMO / "website", Path(home, "server")
    author, hour = "", 0

    def git(*args: str, folder: Path = site) -> None:
        date = f"2026-12-{1 + hour // 24:02}T{hour % 24:02}:00:00Z"
        people = {f"GIT_{who}_{what}": value for who in ("AUTHOR", "COMMITTER")
                  for what, value in (("NAME", author), ("EMAIL", "someone@example.com"), ("DATE", date))}
        subprocess.run(["git", *args], cwd=folder, env=os.environ | GIT_SETTINGS | people, check=True)

    def commit(who: str, title: str, *more: str) -> None:
        nonlocal author, hour
        author, hour = who, hour + 7
        git(*(more or ("commit", "--quiet", "--allow-empty")), "--message", title)

    server.mkdir()
    git("init", "--quiet", "--bare", "--initial-branch=main", folder=server)
    git("init", "--quiet", "--initial-branch=main")
    git("add", "--all")
    commit("Anna", "Start the website")
    commit("Ben", "Build the pages with a script")
    git("tag", "v1.0")
    git("switch", "--quiet", "--create", "fonts")
    commit("Anna", "Load the fonts from the site itself")
    commit("Anna", "Use one font for headings")
    git("switch", "--quiet", "main")
    commit("Ben", "Check the links before a release")
    commit("Ben", "Merge branch 'fonts'", "merge", "--quiet", "--no-ff", "fonts")
    git("branch", "--quiet", "--delete", "fonts")
    git("tag", "v1.1")
    git("remote", "add", "origin", str(server))
    git("remote", "add", "github", "https://github.com/example/website")
    git("push", "--quiet", "origin", "main")
    git("switch", "--quiet", "--create", "gallery")
    commit("Anna", "Add a page for the gallery")
    git("push", "--quiet", "--set-upstream", "origin", "gallery")
    commit("Anna", "Show the photos in a grid")

    changes = {"pages/gallery.html": "<h1>Gallery</h1>\n", "pages/photo.html": "<img>\n",
               "style.css": "body { margin: 1em }\n", "app.js": "console.log('gallery')\n"}
    for name, text in changes.items():
        (site / name).write_text(text)
    date = time.mktime((2026, 12, 28, 10, 24, 0, 0, 0, -1))
    for name in [*changes, "pages"]:
        os.utime(site / name, (date, date))
    git("add", "style.css")
    gh = Path(home, "bin", "gh")
    gh.parent.mkdir()
    gh.write_text(f"#!/bin/sh\ncat <<'END'\n{PULLS}END\n")
    gh.chmod(0o755)


def capture(keys: list[str], home: str) -> str:
    tmux = ["tmux", "-L", "tfm-screenshot", "-f", "/dev/null"]
    config = Path(home, "tfm", "config.toml")
    config.parent.mkdir(exist_ok=True)
    config.write_text('theme = "Tokyo Night"\n')
    program = [str(ROOT / "target/release/tfm"), str(DEMO / "website"), str(DEMO / "backup")]
    size = ["-x", str(COLUMNS), "-y", str(ROWS)]
    env = ["env", f"XDG_CONFIG_HOME={home}", "COLORTERM=truecolor", "SSH_CONNECTION=none",
           f"PATH={home}/bin:{os.environ['PATH']}", *(f"{k}={v}" for k, v in GIT_SETTINGS.items())]
    subprocess.run([*tmux, "new-session", "-d", *size, *env, *program], check=True)
    try:
        time.sleep(1)
        for key in keys:
            subprocess.run([*tmux, "send-keys", key], check=True)
            time.sleep(0.3)
        # The first preview waits for the terminal to say whether it can show pictures.
        time.sleep(3)
        shown = subprocess.run([*tmux, "capture-pane", "-p", "-e", "-N"], check=True, capture_output=True, text=True)
        return shown.stdout
    finally:
        subprocess.run([*tmux, "kill-server"], check=True)


def colour(codes: list[int]) -> str:
    """The colour after 38 or 48. The theme uses only 24-bit ones."""
    kind = codes.pop(0)
    if kind != 2:
        raise ValueError("Not a 24-bit colour. Is COLORTERM respected?")
    red, green, blue = codes.pop(0), codes.pop(0), codes.pop(0)
    return f"#{red:02x}{green:02x}{blue:02x}"


def runs(line: str, style: dict):
    """Pieces of a line with their style, which carries on to the next line."""
    for codes, text in re.findall(r"\x1b\[([\d;]*)m|([^\x1b]+)", line):
        if text:
            yield text, dict(style)
            continue
        numbers = [int(c or 0) for c in codes.split(";")]
        while numbers:
            match numbers.pop(0):
                case 0: style.clear()
                case 1: style["bold"] = True
                case 2: style["dim"] = True
                case 3: style["italic"] = True
                case 4: style["underline"] = True
                case 7: style["reverse"] = True
                case 38: style["fg"] = colour(numbers)
                case 48: style["bg"] = colour(numbers)
                case 39: style.pop("fg", None)
                case 49: style.pop("bg", None)


def svg(screen: str, title: str) -> str:
    width, height = COLUMNS * CELL_WIDTH + 2 * MARGIN, ROWS * CELL_HEIGHT + BAR + MARGIN
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width:g} {height:g}" role="img" aria-label="{title}">',
        f'<rect width="{width:g}" height="{height:g}" rx="10" fill="{BACKGROUND}"/>',
        *(f'<circle cx="{20 + i * 18}" cy="15" r="5.5" fill="{c}"/>'
          for i, c in enumerate(["#ff5f57", "#febc2e", "#28c840"])),
        f'<g font-family="{FONTS}" font-size="{FONT_SIZE}">',
    ]
    style: dict = {}
    for row, line in enumerate(screen.splitlines()[:ROWS]):
        column, top = 0, BAR + row * CELL_HEIGHT
        for text, s in runs(line, style):
            left, length = MARGIN + column * CELL_WIDTH, len(text) * CELL_WIDTH
            column += len(text)
            fg, bg = s.get("fg", FOREGROUND), s.get("bg", BACKGROUND)
            if s.get("reverse"):
                fg, bg = bg, fg
            if bg != BACKGROUND:
                # Slightly larger, so that no gaps show between the cells.
                out.append(f'<rect x="{left:.1f}" y="{top}" width="{length + .3:.1f}" '
                           f'height="{CELL_HEIGHT + .3}" fill="{bg}"/>')
            more = ' font-weight="bold"' if s.get("bold") else ""
            more += ' font-style="italic"' if s.get("italic") else ""
            more += ' text-decoration="underline"' if s.get("underline") else ""
            more += ' opacity="0.6"' if s.get("dim") else ""
            # Without long gaps, because spaces in SVG text collapse.
            for word in re.finditer(r"\S+(?: \S+)*", text):
                x, length = left + word.start() * CELL_WIDTH, len(word[0]) * CELL_WIDTH
                out.append(f'<text x="{x:.1f}" y="{top + 13.5}" textLength="{length:.1f}" fill="{fg}"{more}>'
                           f"{html.escape(word[0])}</text>")
    return "\n".join([*out, "</g>", "</svg>", ""])


def main() -> int:
    if DEMO.exists():
        print(f"{DEMO} exists already. Move it away first.", file=sys.stderr)
        return 1
    IMAGES.mkdir(parents=True, exist_ok=True)
    try:
        for name, keys in SHOTS.items():
            with tempfile.TemporaryDirectory() as home:
                make_files()
                if name == "git":
                    make_repository(home)
                (IMAGES / f"{name}.svg").write_text(svg(capture(keys, home), f"tfm: {name}"), encoding="utf-8")
    finally:
        shutil.rmtree(DEMO, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
