#!/bin/sh
# Print a git tree id for the working tree as it is: tracked changes and untracked
# files, ignored files left out. It writes git objects only, through a temporary
# index; no ref, index, stash or file changes. Pass two ids to review-round as
# `since` and `upto`, or compare them with `git diff <since> <upto>`.
set -eu
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
cp "$(git rev-parse --git-path index)" "$tmp"
GIT_INDEX_FILE=$tmp git add -A
GIT_INDEX_FILE=$tmp git write-tree
