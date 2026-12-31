#!/bin/bash
# Builds tfm for the targets given and packs each program with the licence, as it is released, in the folder `programs`.
#
#     scripts/build_programs.sh aarch64-apple-darwin x86_64-apple-darwin
set -euo pipefail
cd "$(dirname "$0")/.."

rm -rf programs
mkdir programs
for target in "$@"; do
  case $target in
    aarch64-apple-darwin) file=tfm-macos-arm64.tar.gz ;;
    x86_64-apple-darwin) file=tfm-macos-x64.tar.gz ;;
    x86_64-pc-windows-msvc)
      file=tfm-windows-x64.zip
      # So that tfm doesn't need the Visual C++ runtime installed.
      export RUSTFLAGS="-C target-feature=+crt-static"
      ;;
    *) echo "Unknown target: $target" >&2; exit 2 ;;
  esac
  cargo build --release --locked --target "$target"
  built=target/$target/release
  case $file in
    *.tar.gz) tar -czf "programs/$file" -C "$built" tfm -C "$PWD" LICENSE ;;
    *.zip)
      cp "$built/tfm.exe" LICENSE programs
      (cd programs && 7z a "$file" tfm.exe LICENSE && rm tfm.exe LICENSE)
      ;;
  esac
done
ls -l programs
