#!/usr/bin/env bash
set -euo pipefail
if [[ $# != 1 || -e "$1" ]]; then
  echo 'Usage: scripts/export-public-source.sh NEW_OUTPUT.tar.gz' >&2
  exit 1
fi
repository=$(git -C "$(dirname "$0")/.." rev-parse --show-toplevel)
if [[ -n "$(git -C "$repository" status --porcelain --untracked-files=normal)" ]]; then
  echo 'Commit or resolve working-tree changes before exporting HEAD.' >&2
  exit 1
fi
output=$1
if [[ "$output" != /* ]]; then output="$PWD/$output"; fi
tmp="${output}.tmp.$$"
trap 'rm -f "$tmp"' EXIT
git -C "$repository" archive --format=tar.gz --output="$tmp" HEAD \
  .gitignore .env.example .node-version .github .agents AGENTS.md CLAUDE.md CONTRIBUTING.md PRODUCT.md REVIEW.md dev Cargo.toml Cargo.lock deny.toml rust-toolchain.toml LICENSE NOTICE README.md \
  assets crates docs examples models npm runtime scripts tests vendor xtask
mv "$tmp" "$output"
trap - EXIT
