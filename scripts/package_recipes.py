"""Writes the Homebrew formula and the Scoop manifest of a release.

    package_recipes.py VERSION SHA256SUMS TAP_DIR BUCKET_DIR

SHA256SUMS is the checksum file of the release. Used by .github/workflows/release.yml.
"""

import json
import re
import sys
from pathlib import Path

HOMEPAGE = "https://github.com/pbeast/tfm"
MAC_ARM = "tfm-macos-arm64.tar.gz"
MAC_INTEL = "tfm-macos-x64.tar.gz"
WINDOWS = "tfm-windows-x64.zip"


def read_sums(text: str) -> dict[str, str]:
    """Checksums by file name, all of them present and well-formed."""
    sums = {}
    for line in text.splitlines():
        checksum, _, name = line.partition(" ")
        sums[name.strip().removeprefix("*")] = checksum
    for name in (MAC_ARM, MAC_INTEL, WINDOWS):
        if not re.fullmatch(r"[0-9a-f]{64}", sums.get(name, "")):
            raise ValueError(f"No valid checksum of {name}.")
    return sums


def url(version: str, name: str) -> str:
    return f"{HOMEPAGE}/releases/download/v{version}/{name}"


def formula(version: str, sums: dict[str, str]) -> str:
    return f'''# Written by the release workflow of {HOMEPAGE}. Changes here are overwritten.
class Tfm < Formula
  desc "Two-panel terminal file manager in the spirit of FAR"
  homepage "{HOMEPAGE}"
  version "{version}"
  if Hardware::CPU.arm?
    url "{url(version, MAC_ARM)}"
    sha256 "{sums[MAC_ARM]}"
  else
    url "{url(version, MAC_INTEL)}"
    sha256 "{sums[MAC_INTEL]}"
  end
  license "MIT"

  depends_on :macos

  def install
    bin.install "tfm"
  end

  test do
    assert_match version.to_s, shell_output("#{{bin}}/tfm --version")
  end
end
'''


def manifest(version: str, sums: dict[str, str]) -> str:
    fields = {
        "version": version,
        "description": "Two-panel terminal file manager in the spirit of FAR",
        "homepage": HOMEPAGE,
        "license": "MIT",
        "notes": "Windows support is early: the Recycle Bin isn't supported yet, so tfm can only delete permanently.",
        "architecture": {"64bit": {"url": url(version, WINDOWS), "hash": sums[WINDOWS]}},
        "bin": "tfm.exe",
    }
    return json.dumps(fields, indent=4) + "\n"


def main(argv: list[str]) -> int:
    if len(argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    version, sums_file, tap, bucket = argv
    sums = read_sums(Path(sums_file).read_text(encoding="utf-8"))
    for path, text in [
        (Path(tap, "Formula", "tfm.rb"), formula(version, sums)),
        (Path(bucket, "bucket", "tfm.json"), manifest(version, sums)),
    ]:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
