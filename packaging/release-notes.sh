#!/usr/bin/env bash
# Print the docs/CHANGELOG.md section of a version, for its release page.
#   packaging/release-notes.sh 0.1.0
set -euo pipefail
cd "$(dirname "$0")/.."
version=${1:?usage: release-notes.sh <version>}
notes=$(awk -v heading="## [$version]" '
  index($0, "## ") == 1 { inside = index($0, heading) == 1; next }
  inside
' docs/CHANGELOG.md)
if [ -z "${notes//[[:space:]]/}" ]; then
  echo "docs/CHANGELOG.md has no section for $version" >&2
  exit 1
fi
printf '%s\n' "$notes"
