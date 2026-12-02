#!/bin/sh
# Run one mission-file case: fill step.lua's placeholders and run it through
# the eval channel of <server>, printing the JSON result.
#   run.sh <server> <action> [name] [src] [index]
# action: read | load | write-inplace | write-rename | list-append | list-delete
set -eu
here=$(cd "$(dirname "$0")" && pwd)
server=$1
action=$2
name=${3:-}
src=${4:-}
index=${5:-}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
sed -e "s/<action>/$action/" -e "s/<name>/$name/" -e "s/<src>/$src/" \
  -e "s/<index>/$index/" "$here/step.lua" > "$tmp/step.lua"
cargo run -q -p xtask -- eval "$server" hook "$tmp/step.lua" --timeout 400
