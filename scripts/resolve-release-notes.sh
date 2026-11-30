#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 1 || $# -gt 2 ]]; then
    echo "Usage: $0 <version> [source_sha]" >&2
    exit 2
fi

VERSION="$1"
SOURCE_SHA="${2:-}"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# 1. Prefer an explicit CHANGELOG.md entry if one was authored.
if NOTES=$(bash "$ROOT_DIR/scripts/release-notes.sh" "$VERSION" 2>/dev/null) && [[ -n "${NOTES//[[:space:]]/}" ]]; then
    printf '%s\n' "$NOTES"
    exit 0
fi

# 2. Otherwise try to pull the merged PR title & body from GitHub.
if [[ -n "$SOURCE_SHA" && -n "${GITHUB_REPOSITORY:-}" && -n "${GH_TOKEN:-}" ]] && command -v gh >/dev/null 2>&1; then
    if PR_NOTES=$(gh api "repos/${GITHUB_REPOSITORY}/commits/${SOURCE_SHA}/pulls" 2>/dev/null | python3 -c '
import json, sys
try:
    pulls = json.load(sys.stdin)
except Exception:
    sys.exit(1)
if not isinstance(pulls, list) or not pulls:
    sys.exit(1)
pr = next((p for p in pulls if p.get("base", {}).get("ref") == "main"), pulls[0])
title = (pr.get("title") or "").strip()
number = pr.get("number")
body = (pr.get("body") or "").strip()
if not title:
    sys.exit(1)
header = f"## {title} (#{number})" if number else f"## {title}"
if body:
    print(f"{header}\n\n{body}")
else:
    print(f"{header}\n\n_No additional description was provided in the pull request._")
'); then
        if [[ -n "${PR_NOTES//[[:space:]]/}" ]]; then
            printf '%s\n' "$PR_NOTES"
            exit 0
        fi
    fi
fi

# 3. Generic editable fallback.
SUBJECT=""
if [[ -n "$SOURCE_SHA" ]] && command -v git >/dev/null 2>&1; then
    SUBJECT=$(git -C "$ROOT_DIR" log -1 --pretty=%s "$SOURCE_SHA" 2>/dev/null || true)
fi

printf '## ValheimManager v%s\n\n' "$VERSION"
if [[ -n "$SUBJECT" ]]; then
    printf '%s\n\n' "$SUBJECT"
fi
printf '_No release description was found in the merged PR. You can edit this release on GitHub to add details._\n'
