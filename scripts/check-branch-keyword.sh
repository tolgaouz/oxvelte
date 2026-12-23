#!/usr/bin/env bash
set -euo pipefail

DEFAULT_KEYWORD="kr""ea"

usage() {
  cat <<'EOF'
Usage: scripts/check-branch-keyword.sh [options]

Scans every commit reachable from HEAD after the merge-base with a base ref.
The scan includes commit metadata, commit messages, file paths, and patch text.

Options:
  --keyword <text>       Keyword to search for. Defaults to the built-in target.
  --all                  Scan every commit reachable from any ref.
  --base <ref>           Base ref to compare against. Defaults to origin/main,
                         main, origin/master, then master.
  --case-sensitive       Match with exact casing. Default is case-insensitive.
  -h, --help             Show this help.

Environment:
  MAX_MATCHES_PER_COMMIT Limit printed matching lines per commit. Default: 50.

Exit status:
  0 if no matches are found.
  1 if one or more commits contain the keyword.
EOF
}

keyword="$DEFAULT_KEYWORD"
base_ref=""
case_sensitive=0
scan_all=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --keyword)
      if [ "$#" -lt 2 ]; then
        echo "error: --keyword requires a value" >&2
        exit 2
      fi
      keyword="$2"
      shift 2
      ;;
    --base)
      if [ "$#" -lt 2 ]; then
        echo "error: --base requires a ref" >&2
        exit 2
      fi
      base_ref="$2"
      shift 2
      ;;
    --all)
      scan_all=1
      shift
      ;;
    --case-sensitive)
      case_sensitive=1
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [ -z "$keyword" ]; then
  echo "error: keyword must not be empty" >&2
  exit 2
fi

repo_root="$(git rev-parse --show-toplevel 2>/dev/null)"
cd "$repo_root"

branch="$(git branch --show-current 2>/dev/null || true)"
if [ -z "$branch" ]; then
  branch="HEAD"
fi

resolve_default_base() {
  for ref in origin/main main origin/master master; do
    if git rev-parse --verify --quiet "$ref^{commit}" >/dev/null; then
      printf '%s\n' "$ref"
      return 0
    fi
  done
  return 1
}

if [ "$scan_all" -eq 1 ]; then
  if [ -n "$base_ref" ]; then
    echo "error: --base cannot be used with --all" >&2
    exit 2
  fi

  commits="$(git rev-list --reverse --all)"
  scope="across all refs"
else
  if [ -z "$base_ref" ]; then
    if ! base_ref="$(resolve_default_base)"; then
      echo "error: could not find a default base ref; pass --base <ref>" >&2
      exit 2
    fi
  fi

  if ! git rev-parse --verify --quiet "$base_ref^{commit}" >/dev/null; then
    echo "error: base ref does not resolve to a commit: $base_ref" >&2
    exit 2
  fi

  base_commit="$(git merge-base --fork-point "$base_ref" HEAD 2>/dev/null || true)"
  if [ -z "$base_commit" ]; then
    base_commit="$(git merge-base "$base_ref" HEAD 2>/dev/null || true)"
  fi
  if [ -z "$base_commit" ]; then
    echo "error: could not find merge-base between $base_ref and HEAD" >&2
    exit 2
  fi

  commits="$(git rev-list --reverse "${base_commit}..HEAD")"
  scope="on $branch since $base_ref ($(git rev-parse --short "$base_commit"))"
fi
if [ -z "$commits" ]; then
  echo "No commits to scan."
  exit 0
fi

commit_count="$(printf '%s\n' "$commits" | sed '/^$/d' | wc -l | tr -d ' ')"
max_matches="${MAX_MATCHES_PER_COMMIT:-50}"
if ! [[ "$max_matches" =~ ^[0-9]+$ ]]; then
  echo "error: MAX_MATCHES_PER_COMMIT must be a non-negative integer" >&2
  exit 2
fi

grep_args=(-nF)
if [ "$case_sensitive" -eq 0 ]; then
  grep_args=(-niF)
fi

echo "Scanning $commit_count commit(s) $scope for: $keyword"

matched_commits=0
while IFS= read -r commit; do
  [ -n "$commit" ] || continue

  matches="$(
    git show --text --no-ext-diff --find-renames --find-copies --format=fuller "$commit" -- |
      grep "${grep_args[@]}" -- "$keyword" || true
  )"

  if [ -z "$matches" ]; then
    continue
  fi

  matched_commits=$((matched_commits + 1))
  short_commit="$(git rev-parse --short "$commit")"
  subject="$(git log -1 --format=%s "$commit")"
  echo
  echo "MATCH $short_commit $subject"
  if [ "$max_matches" -eq 0 ]; then
    continue
  fi
  printf '%s\n' "$matches" | sed -n "1,${max_matches}p" | sed 's/^/  /'
  total_matches="$(printf '%s\n' "$matches" | wc -l | tr -d ' ')"
  if [ "$total_matches" -gt "$max_matches" ]; then
    omitted=$((total_matches - max_matches))
    echo "  ... $omitted additional matching line(s) omitted"
  fi
done <<EOF
$commits
EOF

if [ "$matched_commits" -gt 0 ]; then
  echo
  echo "Found matches in $matched_commits commit(s)."
  exit 1
fi

echo "No matches found."
