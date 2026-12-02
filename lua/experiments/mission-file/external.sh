#!/bin/sh
# Mission file probe, Linux side: a native process changes the .miz that DCS
# under Wine is running. Run it where the profile's files are, as the user
# that owns them (on a docker-wine target, `docker exec -u <user>` in the game
# container):
#   external.sh <profile> copy     overwrite np-mf-s.miz in place with np-mf-b.miz
#   external.sh <profile> rename   write np-mf-c.miz to np-mf-s.tmp and rename it
#                                  over np-mf-s.miz
set -eu
cd "$1/nanoprobe/dev/missions"
case $2 in
copy) cp np-mf-b.miz np-mf-s.miz && cmp np-mf-b.miz np-mf-s.miz && echo 'copy ok' ;;
rename) cp np-mf-c.miz np-mf-s.tmp && mv -f np-mf-s.tmp np-mf-s.miz && echo 'rename ok' ;;
*) echo "unknown case $2" >&2; exit 2 ;;
esac
