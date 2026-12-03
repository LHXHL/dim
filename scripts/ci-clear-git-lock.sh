#!/usr/bin/env bash
set -euo pipefail

require_dir() {
  if [ ! -d "$1" ] || [ ! -r "$1" ] || [ ! -x "$1" ]; then
    echo "::error::Not a readable directory: $1" >&2
    exit 1
  fi
}
child_absent() {
  local parent="$1" name="$2" names status
  if ! names=$(ls -A "$parent" 2>/dev/null); then
    return 2
  fi
  status=0
  grep -Fx -- "$name" <<< "$names" >/dev/null || status=$?
  case "$status" in
    0) return 1 ;;
    1) return 0 ;;
    *) return 2 ;;
  esac
}
if [ ! -e "$GITHUB_WORKSPACE" ] && [ ! -L "$GITHUB_WORKSPACE" ]; then
  parent=$(dirname "$GITHUB_WORKSPACE")
  name=$(basename "$GITHUB_WORKSPACE")
  if [ -e "$parent" ] || [ -L "$parent" ]; then
    require_dir "$parent"
    if child_absent "$parent" "$name"; then
      exit 0
    fi
    echo "::error::Cannot confirm whether the workspace exists: $GITHUB_WORKSPACE" >&2
    exit 1
  fi
  if [ -n "${RUNNER_WORKSPACE:-}" ] && [ -d "$RUNNER_WORKSPACE" ] &&
     [ -r "$RUNNER_WORKSPACE" ] && [ -x "$RUNNER_WORKSPACE" ]; then
    if child_absent "$RUNNER_WORKSPACE" "$(basename "$parent")"; then
      exit 0
    fi
  fi
  echo "::error::Cannot confirm whether the workspace exists: $GITHUB_WORKSPACE" >&2
  exit 1
fi
require_dir "$GITHUB_WORKSPACE"
git_dir="$GITHUB_WORKSPACE/.git"
if [ ! -e "$git_dir" ] && [ ! -L "$git_dir" ]; then
  if child_absent "$GITHUB_WORKSPACE" ".git"; then
    exit 0
  fi
  echo "::error::Cannot confirm whether .git exists: $git_dir" >&2
  exit 1
fi
require_dir "$git_dir"
lock_file="$git_dir/config.lock"
if [ ! -e "$lock_file" ] && [ ! -L "$lock_file" ]; then
  if child_absent "$git_dir" "config.lock"; then
    exit 0
  fi
  echo "::error::Cannot confirm whether the lock exists: $lock_file" >&2
  exit 1
fi
if [ -L "$git_dir" ]; then
  echo "::error::Refusing to remove a lock from a linked checkout: $git_dir" >&2
  exit 1
fi
actual_git=$(git -C "$GITHUB_WORKSPACE" rev-parse --git-dir 2>/dev/null) || {
  echo "::error::Cannot resolve the git directory for $git_dir" >&2
  exit 1
}
if [ "$actual_git" != ".git" ]; then
  echo "::error::Refusing to remove a lock from a different checkout: $git_dir resolves to $actual_git" >&2
  exit 1
fi
prefix=$(git -C "$GITHUB_WORKSPACE" rev-parse --show-prefix 2>/dev/null) || {
  echo "::error::Cannot resolve the checkout root for $git_dir" >&2
  exit 1
}
if [ -n "$prefix" ]; then
  echo "::error::Refusing to remove a lock from a different checkout: $git_dir is not the checkout root" >&2
  exit 1
fi
expected="https://github.com/$GITHUB_REPOSITORY"
actual_remote=$(git -C "$GITHUB_WORKSPACE" config --local --get remote.origin.url 2>/dev/null) || {
  echo "::error::Cannot read the checkout origin for $git_dir" >&2
  exit 1
}
if [ "$actual_remote" != "$expected" ] && [ "$actual_remote" != "$expected.git" ]; then
  echo "::error::Refusing to remove a lock from a different checkout: $git_dir has origin ${actual_remote:-<none>}, expected $expected" >&2
  exit 1
fi
if ! rm -f "$lock_file"; then
  echo "::error::Cannot remove stale git lock: $lock_file" >&2
  exit 1
fi
if ! child_absent "$git_dir" "config.lock"; then
  echo "::error::Stale git lock remains or cannot be confirmed removed: $lock_file" >&2
  exit 1
fi
