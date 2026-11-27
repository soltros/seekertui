#!/usr/bin/env bash
set -euo pipefail

REPOSITORY="${GITHUB_REPOSITORY:-soltros/seekertui}"
DESCRIPTION="Social-free Soulseek terminal client built with Ratatui and slskd"
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"

if ! command -v gh >/dev/null 2>&1; then
  echo "GitHub CLI (gh) is required. Install it from https://cli.github.com/" >&2
  exit 1
fi
if ! gh auth status >/dev/null 2>&1; then
  echo "GitHub CLI is not authenticated. Run: gh auth login -h github.com" >&2
  exit 1
fi

if ! grep -q '^license = "GPL-3.0-or-later"$' Cargo.toml || \
   ! grep -q 'GNU GENERAL PUBLIC LICENSE' LICENSE || \
   ! grep -q 'Version 3, 29 June 2007' LICENSE; then
  echo "GPLv3 metadata or LICENSE file is missing; refusing to publish." >&2
  exit 1
fi

if [[ -n "$(git status --porcelain)" ]]; then
  echo "There are uncommitted changes. Commit them before publishing:" >&2
  git status --short >&2
  exit 1
fi

BRANCH="$(git branch --show-current)"
if [[ "$BRANCH" != "main" ]]; then
  echo "Expected the main branch, found '$BRANCH'." >&2
  exit 1
fi

if gh repo view "$REPOSITORY" >/dev/null 2>&1; then
  echo "Using existing repository $REPOSITORY"
else
  echo "Creating public repository $REPOSITORY"
  gh repo create "$REPOSITORY" --public --description "$DESCRIPTION"
fi

REMOTE_URL="https://github.com/${REPOSITORY}.git"
if git remote get-url origin >/dev/null 2>&1; then
  git remote set-url origin "$REMOTE_URL"
else
  git remote add origin "$REMOTE_URL"
fi

git push --set-upstream origin main
gh repo edit "$REPOSITORY" --visibility public --default-branch main --description "$DESCRIPTION" \
  --add-topic soulseek --add-topic tui --add-topic ratatui --add-topic slskd

IS_PRIVATE="$(gh repo view "$REPOSITORY" --json isPrivate --jq .isPrivate)"
URL="$(gh repo view "$REPOSITORY" --json url --jq .url)"
if [[ "$IS_PRIVATE" != "false" ]]; then
  echo "GitHub did not report the repository as public: $URL" >&2
  exit 1
fi

echo "Published public GPLv3 repository: $URL"
