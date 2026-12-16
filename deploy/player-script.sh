#!/bin/sh
# The installer as one file, for the Player: install-mestra-remote.ps1 with install-lib.ps1 in place of the line that loads it. The
# Player embeds (and its release signs) single scripts, so nothing it runs as SYSTEM is loaded from beside it.
#   deploy/player-script.sh > <mestra>/player/scripts/remote-host-install.ps1
set -eu
cd "$(dirname "$0")"
line=". (Join-Path \$PSScriptRoot 'install-lib.ps1')"
[ "$(grep -cxF "$line" install-mestra-remote.ps1)" = 1 ] || { echo "the line that loads install-lib.ps1 is not there once" >&2; exit 1; }
while IFS= read -r l || [ -n "$l" ]; do
	if [ "$l" = "$line" ]; then cat install-lib.ps1; else printf '%s\n' "$l"; fi
done < install-mestra-remote.ps1
