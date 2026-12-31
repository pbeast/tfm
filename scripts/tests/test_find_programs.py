import os
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "find_programs.sh"
ALL = ["programs-macOS/tfm-macos-arm64.tar.gz", "programs-macOS/tfm-macos-x64.tar.gz",
       "programs-Windows/tfm-windows-x64.zip"]
# Instead of GitHub: trees and runs are variables, and the files of a run are in the folder with its number.
GH = """#!/bin/bash
case "$*" in
  *git/commits/head*) [ -n "$HEAD_TREE" ] || exit 1; echo "$HEAD_TREE" ;;
  *git/commits/merged*) [ -n "$MERGED_TREE" ] || exit 1; echo "$MERGED_TREE" ;;
  *workflows/ci.yml/runs*head_sha=head*) echo "$RUNS" ;;
  "run download "*) [ -d "$FAKE/$3" ] && cp -R "$FAKE/$3/." "${@: -1}" ;;
  *) exit 1 ;;
esac
"""


class FindPrograms(unittest.TestCase):
    def find(self, runs: dict[str, list[str] | None], head_tree: str = "t1", merged_tree: str = "t1") -> str:
        """What the script prints for these CI runs with their files. None: the files were deleted."""
        with tempfile.TemporaryDirectory() as folder:
            gh = Path(folder, "gh")
            gh.write_text(GH)
            gh.chmod(0o755)
            for run, files in runs.items():
                for name in files or []:
                    path = Path(folder, run, name)
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text("x")
            env = {"PATH": f"{folder}:{os.environ['PATH']}", "FAKE": folder, "GITHUB_REPOSITORY": "a/b",
                   "RUNS": "\n".join(runs), "HEAD_TREE": head_tree, "MERGED_TREE": merged_tree}
            done = subprocess.run(["bash", str(SCRIPT), "head", "merged"], env=os.environ | env, capture_output=True, text=True)
            return done.stdout.strip()

    def test_the_run_with_all_programs(self):
        self.assertEqual(self.find({"7": ALL}), "7")

    def test_runs_without_all_programs_are_left_out(self):
        self.assertEqual(self.find({}), "")
        self.assertEqual(self.find({"7": None}), "")
        # As in a pull request into another branch.
        self.assertEqual(self.find({"7": [ALL[0], ALL[2]]}), "")
        # Nothing of one run must be taken for the next.
        self.assertEqual(self.find({"7": ALL[:2], "8": ALL[2:]}), "")
        self.assertEqual(self.find({"7": ALL[:2], "8": ALL}), "8")

    def test_the_merge_must_have_the_same_files(self):
        self.assertEqual(self.find({"7": ALL}, merged_tree="t2"), "")

    def test_without_an_answer_from_github(self):
        self.assertEqual(self.find({"7": ALL}, head_tree="", merged_tree=""), "")


if __name__ == "__main__":
    unittest.main()
