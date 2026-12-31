#!/bin/bash
# Prints the CI run that built the programs of a merged pull request, or nothing if they have to be built again.
#
#     GITHUB_REPOSITORY=pbeast/tfm scripts/find_programs.sh HEAD_COMMIT MERGE_COMMIT
#
# HEAD_COMMIT is the last commit of the pull request, and MERGE_COMMIT the one it became on `master`. Needs `gh`.
set -euo pipefail
head=$1 merged=$2
api=repos/$GITHUB_REPOSITORY

files_of() { gh api "$api/git/commits/$1" --jq .tree.sha; }
# On their own lines, so that the script ends here without an answer.
built=$(files_of "$head")
released=$(files_of "$merged")
if [ "$built" != "$released" ]; then
  echo "The merge commit has other files than the pull request." >&2
  exit
fi

folder=$(mktemp -d)
trap 'rm -rf "$folder"' EXIT
# Only runs for branches of this repository.
runs=$(gh api "$api/actions/workflows/ci.yml/runs?head_sha=$head&event=pull_request&status=success" \
  --jq ".workflow_runs[] | select(.head_repository.full_name == \"$GITHUB_REPOSITORY\") | .id")
for run in $runs; do
  rm -rf "${folder:?}"/*
  # Fails if there are none, or GitHub has deleted them. The Intel program is only in pull requests into `master`.
  if gh run download "$run" --repo "$GITHUB_REPOSITORY" --name programs-macOS --name programs-Windows --dir "$folder" >&2 &&
    [ "$(find "$folder" -type f -exec basename {} \; | sort | xargs)" = \
      "tfm-macos-arm64.tar.gz tfm-macos-x64.tar.gz tfm-windows-x64.zip" ]; then
    echo "$run"
    exit
  fi
done
echo "No CI run has all the programs." >&2
