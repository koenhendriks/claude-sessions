#!/bin/sh
# Prints release notes for <tag>: the commits since the previous vX.Y.Z tag, install instructions and a compare link.
# Shared by .gitlab-ci.yml and .github/workflows/release.yml; needs the full history (fetch depth 0).
# Usage: tools/release-notes.sh <tag> <compare URL prefix, e.g. https://github.com/owner/repo/compare>
set -eu
tag=$1 compare=$2
previous=$(git describe --tags --abbrev=0 --match 'v[0-9]*.[0-9]*.[0-9]*' "$tag^" 2>/dev/null || true)
range=${previous:+$previous..}$tag

echo "## Changes"
echo
git log --no-merges --pretty='- %s (%h)' "$range"
echo
echo "## Install"
echo
echo "Arch Linux: \`yay -S claude-sessions-bin\` (prebuilt) or \`yay -S claude-sessions\` (builds from source)."
echo
echo "Any x86_64 Linux: download \`claude-sessions-x86_64-linux\` below (static), then:"
echo
echo '```'
echo "chmod +x claude-sessions-x86_64-linux && mv claude-sessions-x86_64-linux ~/.local/bin/claude-sessions"
echo '```'
if [ -n "$previous" ]; then
	echo
	echo "**Full changelog:** $compare/$previous...$tag"
fi
