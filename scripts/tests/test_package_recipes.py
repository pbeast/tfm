import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import package_recipes

ARM, INTEL, WINDOWS = "a" * 64, "b" * 64, "c" * 64
SUMS = f"{ARM}  tfm-macos-arm64.tar.gz\n{INTEL}  tfm-macos-x64.tar.gz\n{WINDOWS}  tfm-windows-x64.zip\n"
BASE = "https://github.com/pbeast/tfm/releases/download/v0.2.0"


class PackageRecipes(unittest.TestCase):
    def test_the_formula_has_each_checksum_with_its_own_file(self):
        text = package_recipes.formula("0.2.0", package_recipes.read_sums(SUMS))
        lines = [line.strip() for line in text.splitlines()]
        for name, checksum in [("tfm-macos-arm64.tar.gz", ARM), ("tfm-macos-x64.tar.gz", INTEL)]:
            at = lines.index(f'url "{BASE}/{name}"')
            self.assertEqual(lines[at + 1], f'sha256 "{checksum}"')
        self.assertIn('version "0.2.0"', lines)
        arm, other = lines.index("if Hardware::CPU.arm?"), lines.index("else")
        self.assertLess(arm, lines.index(f'sha256 "{ARM}"'))
        self.assertLess(lines.index(f'sha256 "{ARM}"'), other)
        self.assertLess(other, lines.index(f'sha256 "{INTEL}"'))

    def test_the_manifest(self):
        manifest = json.loads(package_recipes.manifest("0.2.0", package_recipes.read_sums(SUMS)))
        self.assertEqual(manifest["version"], "0.2.0")
        self.assertEqual(manifest["license"], "MIT")
        self.assertEqual(manifest["bin"], "tfm.exe")
        self.assertEqual(
            manifest["architecture"], {"64bit": {"url": f"{BASE}/tfm-windows-x64.zip", "hash": WINDOWS}}
        )

    def test_sums_must_be_complete_and_well_formed(self):
        with self.assertRaisesRegex(ValueError, "tfm-windows-x64.zip"):
            package_recipes.read_sums("\n".join(SUMS.splitlines()[:2]))
        for bad in ["c" * 63, "z" * 64]:
            with self.assertRaisesRegex(ValueError, "tfm-windows-x64.zip"):
                package_recipes.read_sums(SUMS.replace(WINDOWS, bad))

    def test_writes_both_files(self):
        with tempfile.TemporaryDirectory() as folder:
            sums, tap, bucket = Path(folder, "SHA256SUMS"), Path(folder, "tap"), Path(folder, "bucket")
            sums.write_text(SUMS)
            self.assertEqual(package_recipes.main(["0.2.0", str(sums), str(tap), str(bucket)]), 0)
            self.assertIn(ARM, (tap / "Formula/tfm.rb").read_text())
            self.assertIn(WINDOWS, (bucket / "bucket/tfm.json").read_text())


if __name__ == "__main__":
    unittest.main()
