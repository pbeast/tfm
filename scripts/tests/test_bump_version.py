import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import bump_version

MANIFEST = """[workspace]
members = ["crates/tfm"]

[workspace.metadata.other]
version = "3.4.5"

[workspace.package]
version = "0.1.0"
rust-version = "1.90"

[dependencies.zip]
version = "9.10.1"
"""


class BumpVersion(unittest.TestCase):
    def test_bump(self):
        self.assertEqual(bump_version.bump("1.4.7", "major"), "2.0.0")
        self.assertEqual(bump_version.bump("1.4.7", "minor"), "1.5.0")
        self.assertEqual(bump_version.bump("1.4.7", "patch"), "1.4.8")

    def test_parse_labels(self):
        self.assertEqual(bump_version.parse_labels('["minor", "bug"]'), ["minor", "bug"])
        self.assertEqual(bump_version.parse_labels("minor, docs"), ["minor", "docs"])
        self.assertEqual(bump_version.parse_labels("[]"), [])
        self.assertEqual(bump_version.parse_labels(""), [])

    def test_target_needs_exactly_one_bump_label(self):
        self.assertEqual(bump_version.target(["minor", "docs"], "0.1.0"), "0.2.0")
        self.assertIsNone(bump_version.target(["docs"], "0.1.0"))
        self.assertIsNone(bump_version.target(["minor", "patch"], "0.1.0"))

    def test_only_the_workspace_version_changes(self):
        self.assertEqual(bump_version.read_version(MANIFEST), "0.1.0")
        updated = bump_version.with_version(MANIFEST, "0.2.0")
        self.assertEqual(updated, MANIFEST.replace('"0.1.0"', '"0.2.0"'))

    def test_a_missing_version_is_an_error(self):
        with self.assertRaises(ValueError):
            bump_version.read_version('[workspace.package]\nedition = "2024"\n\n[x]\nversion = "1.0.0"\n')

    def test_the_real_manifest_is_readable(self):
        self.assertTrue(bump_version.read_version(bump_version.MANIFEST.read_text(encoding="utf-8")))

    def test_check(self):
        self.assertIsNone(bump_version.check(["minor"], "0.1.0", "0.2.0"))
        self.assertIn("Add one of the labels", bump_version.check([], "0.1.0", "0.1.0"))
        self.assertIn("only one", bump_version.check(["minor", "patch"], "0.1.0", "0.2.0"))
        self.assertIn("set 0.1.1", bump_version.check(["patch"], "0.1.0", "0.2.0"))

    def test_status(self):
        source = ["crates/tfm/src/main.rs"]
        for labels, current, files, state in [
            ([], "0.1.0", source, "pending"),
            (["patch"], "0.1.0", source, "pending"),
            (["patch"], "0.1.1", [*source, "Cargo.toml"], "success"),
            (["patch", "minor"], "0.1.1", source, "pending"),
            ([], "0.1.0", ["README.md", "LICENSE", "docs/images/panels.svg"], "success"),
            ([], "0.1.0", ["README.md", "crates/docs/x.md"], "pending"),
            ([], "0.1.0", [], "pending"),
        ]:
            with self.subTest(labels=labels, current=current, files=files):
                self.assertEqual(bump_version.status(labels, "0.1.0", current, files)["state"], state)

    def test_documentation_only(self):
        cases = [
            (["README.md", "LICENSE", "docs/windows-sftp.md"], True),
            (["README.md", "crates/tfm/src/draw.rs"], False),
            (["docs/x.md", ".github/workflows/ci.yml"], False),
            (["crates/docs/README.md"], False),
            ([], False),
        ]
        for files, expected in cases:
            with self.subTest(files=files):
                self.assertEqual(bump_version.documentation_only(files), expected)

    def test_the_status_description_fits_github(self):
        status = bump_version.status(["patch"], "100.100.100", "100.100.100", ["src/x.rs"])
        self.assertLessEqual(len(status["description"]), 140)


if __name__ == "__main__":
    unittest.main()
