#!/usr/bin/env bash
# Refuses anything in the tree that names the machine or the person it was written on.
#
# The repository is public and its measurement results are produced on a developer's machine, so a path, a
# user name, a host name or an address can ride in on a log line. The patterns are derived from the machine
# running the scan; nothing personal is written in this file. Extra patterns, one extended regex per line, are
# read from $TARAE_SCAN_EXTRA (default ~/.config/tarae-scan-extra) when that file exists.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

patterns=()
[ -n "${USER:-}" ] && [ "${#USER}" -ge 4 ] && patterns+=("\b${USER}\b")
host="$(hostname -s 2>/dev/null || true)"
[ "${#host}" -ge 4 ] && patterns+=("${host}")
patterns+=(
  '/Users/[A-Za-z0-9._-]+'
  '/home/[a-z][a-z0-9._-]+/'
  '/private/tmp/claude'
  '[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+\.(com|net|org|io|ai|dev|kr)\b'
  '\b(10|192\.168|172\.(1[6-9]|2[0-9]|3[01])|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7]))\.[0-9]+\.[0-9]+(\.[0-9]+)?\b'
  '\.ts\.net\b'
  '(api[_-]?key|secret|token|passwd|password)[\"'"'"' ]*[:=][\"'"'"' ]*[A-Za-z0-9/+_-]{16,}'
)
extra="${TARAE_SCAN_EXTRA:-$HOME/.config/tarae-scan-extra}"
if [ -f "$extra" ]; then
  while IFS= read -r line; do [ -n "$line" ] && patterns+=("$line"); done < "$extra"
fi

# Addresses a commit is allowed to carry: the bot address of the co-author trailer never reaches a file, and
# the licence's holder is a handle, not a mailbox.
allow='noreply@anthropic\.com|midagedev@gmail\.com|user@example\.(com|org)|/home/user/|/Users/me/'

# Matches in `text`, with the allowed ones removed. grep exits 1 for "none" and 2 for "could not"; only the
# first is an answer, so the second fails the scan instead of reading as clean.
matches() {
  local pattern="$1" out rc=0
  out="$(grep -I -n -E -e "$pattern" "${@:2}" 2>&1)" || rc=$?
  if [ "$rc" -gt 1 ]; then
    echo "scan: grep failed on a pattern (exit $rc)" >&2
    exit 2
  fi
  printf '%s\n' "$out" | grep -v -E "$allow" | grep -v '^$' || true
}

status=0
if [ "${1:-}" = "--history" ]; then
  # Every line any commit ever added, on every ref: a file removed later is still published by a push.
  log="$(mktemp)"
  trap 'rm -f "$log"' EXIT
  git log -p --all --no-color --format='commit %H%n%an <%ae>%n%B' -- . ':(exclude)scripts/scan.sh' ':(exclude)Cargo.lock' > "$log"
  for pattern in "${patterns[@]}"; do
    hits="$(matches "$pattern" "$log")"
    if [ -n "$hits" ]; then
      printf '%s\n' "$hits" | awk -F: '{print "scan: history line " $1}' | awk 'NR<=20'
      status=1
    fi
  done
  [ "$status" -eq 0 ] && echo "scan: history clean"
  exit "$status"
fi

files=()
while IFS= read -r f; do
  case "$f" in Cargo.lock | scripts/scan.sh) ;; *) [ -f "$f" ] && files+=("$f") ;; esac
done < <(git ls-files --cached --others --exclude-standard)
for pattern in "${patterns[@]}"; do
  hits="$(matches "$pattern" "${files[@]}")"
  if [ -n "$hits" ]; then
    # The match is not echoed whole: a scan log must not become the leak.
    printf '%s\n' "$hits" | awk -F: '{print "scan: " $1 ":" $2}' | sort -u | awk 'NR<=20'
    status=1
  fi
done
[ "$status" -eq 0 ] && echo "scan: clean"
exit "$status"
