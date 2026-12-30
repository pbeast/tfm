"""Version bumps driven by the pull request labels `major`, `minor`, and `patch`.

    bump_version.py current [FILE|-]                  print the version in Cargo.toml (or standard input)
    bump_version.py target LABELS BASE                print BASE bumped by the one bump label in LABELS, or nothing
    bump_version.py set VERSION                       write VERSION to Cargo.toml and Cargo.lock
    bump_version.py status LABELS BASE CURRENT        print the commit status (JSON) of a pull request at version
                                                      CURRENT that changes the files listed on standard input
    bump_version.py code                              print true if the files listed on standard input are more than
                                                      documentation, otherwise false

LABELS is a JSON list of label names or a comma-separated list. Used by .github/workflows/version-bump.yml,
version.yml and ci.yml.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

KINDS = ("major", "minor", "patch")
MANIFEST = Path(__file__).resolve().parent.parent / "Cargo.toml"
# Pull requests that change only these need no version bump and no tests, like those in docs/.
UNVERSIONED = ("README.md", "LICENSE")
# Only in [workspace.package]: dependencies can have such lines too.
_VERSION_LINE = re.compile(r'(^\[workspace\.package\]\n(?:[^\[\n].*\n|\n)*?version = )"(\d+\.\d+\.\d+)"$', re.MULTILINE)


def parse_labels(text: str) -> list[str]:
    text = text.strip()
    if text.startswith("["):
        return [str(name) for name in json.loads(text)]
    return [name.strip() for name in text.split(",") if name.strip()]


def bump_labels(labels: list[str]) -> list[str]:
    return [name for name in labels if name in KINDS]


def read_version(text: str) -> str:
    match = _VERSION_LINE.search(text)
    if match is None:
        raise ValueError('No `version = "X.Y.Z"` line in [workspace.package] of Cargo.toml.')
    return match.group(2)


def bump(version: str, kind: str) -> str:
    major, minor, patch = (int(part) for part in version.split("."))
    if kind == "major":
        return f"{major + 1}.0.0"
    if kind == "minor":
        return f"{major}.{minor + 1}.0"
    if kind == "patch":
        return f"{major}.{minor}.{patch + 1}"
    raise ValueError(f"Unknown bump kind: {kind}.")


def target(labels: list[str], base: str) -> str | None:
    kinds = bump_labels(labels)
    return bump(base, kinds[0]) if len(kinds) == 1 else None


def with_version(text: str, version: str) -> str:
    read_version(text)
    return _VERSION_LINE.sub(rf'\g<1>"{version}"', text, count=1)


def check(labels: list[str], base: str, current: str) -> str | None:
    """An error message, or None when the version is right."""
    kinds = bump_labels(labels)
    if not kinds:
        return "Add one of the labels major, minor, or patch to this pull request."
    if len(kinds) > 1:
        return f"Keep only one of the labels major, minor, and patch (found {', '.join(kinds)})."
    expected = bump(base, kinds[0])
    if current != expected:
        return (
            f"The version is {current}; the {kinds[0]} label needs {expected}. "
            f"Wait for the bump commit, or run `scripts/bump_version.py set {expected}`."
        )
    return None


def documentation_only(files: list[str]) -> bool:
    """False without files: then something went wrong, and skipping the tests would hide it."""
    return bool(files) and all(name in UNVERSIONED or name.startswith("docs/") for name in files)


def status(labels: list[str], base: str, current: str, files: list[str]) -> dict[str, str]:
    """The commit status `version`; GitHub accepts descriptions of up to 140 characters."""
    if documentation_only(files):
        return {"state": "success", "description": "Documentation only: no version bump needed."}
    problem = check(labels, base, current)
    if problem:
        return {"state": "pending", "description": problem}
    return {"state": "success", "description": f"The version is {current}."}


def main(argv: list[str]) -> int:
    if not argv:
        print(__doc__, file=sys.stderr)
        return 2
    command, args = argv[0], argv[1:]
    if command == "current":
        source = args[0] if args else str(MANIFEST)
        text = sys.stdin.read() if source == "-" else Path(source).read_text(encoding="utf-8")
        print(read_version(text))
        return 0
    if command == "target" and len(args) == 2:
        result = target(parse_labels(args[0]), args[1])
        if result:
            print(result)
        return 0
    if command == "set" and len(args) == 1:
        MANIFEST.write_text(with_version(MANIFEST.read_text(encoding="utf-8"), args[0]), encoding="utf-8")
        subprocess.run(["cargo", "update", "--workspace"], cwd=MANIFEST.parent, check=True)
        return 0
    if command == "status" and len(args) == 3:
        print(json.dumps(status(parse_labels(args[0]), args[1], args[2], sys.stdin.read().splitlines())))
        return 0
    if command == "code" and not args:
        print("false" if documentation_only(sys.stdin.read().splitlines()) else "true")
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
