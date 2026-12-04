#!/usr/bin/env bash
set -euo pipefail

if command -v gh >/dev/null; then
  gh --version
  exit 0
fi

version=2.106.0
package="gh_${version}_linux_amd64"
directory=$(mktemp -d "$RUNNER_TEMP/dim-gh.XXXXXXXX")
curl -fsSL --retry 3 "https://github.com/cli/cli/releases/download/v$version/$package.tar.gz" -o "$directory/$package.tar.gz"
echo "a476449fa9625413c54a3734eded62e9e480e49f421ff08e7f3b3879c059a033  $directory/$package.tar.gz" | sha256sum -c -
tar -xzf "$directory/$package.tar.gz" -C "$directory" "$package/bin/gh"
"$directory/$package/bin/gh" --version
echo "$directory/$package/bin" >> "$GITHUB_PATH"
