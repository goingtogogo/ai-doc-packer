#!/usr/bin/env bash
# Checks probe.sh's AIDM_PROBE_BASE_URL guard. Free and offline: every case uses
# --dry-run, and the guard runs before the Keychain read, so no key is touched and
# nothing is sent. Run: spikes/provider/test_url_guard.sh
set -uo pipefail

PROBE="$(cd "$(dirname "$0")" && pwd)/probe.sh"
failures=0

# expect "accept"|"reject" URL
check() {
  local want="$1" url="$2" got
  if AIDM_PROBE_BASE_URL="$url" "$PROBE" --dry-run >/dev/null 2>&1; then got="accept"; else got="reject"; fi
  if [ "$got" = "$want" ]; then
    echo "ok    $want  $url"
  else
    echo "FAIL  wanted $want, got $got: $url"
    failures=$((failures + 1))
  fi
}

check accept "https://api.tokenfactory.nebius.com/v1"
check accept "http://127.0.0.1:18765/v1"
check accept "http://localhost:18765/v1"
check reject "http://evil.example/v1"
check reject "http://127.0.0.1.evil.example/v1"
check reject "ftp://api.tokenfactory.nebius.com/v1"
# userinfo trick: the real host is the part after '@'
check reject "http://localhost:80@evil.example/v1"
check reject "http://127.0.0.1:18765@evil.example/v1"
check reject "http://localhost/@evil.example/v1"
check reject "https://user@api.tokenfactory.nebius.com/v1"

# A generic BASE_URL must be ignored (the default https URL is used instead).
# Capture first: piping into `head` would kill the probe with SIGPIPE under pipefail.
out="$(BASE_URL="http://evil.example" "$PROBE" --dry-run 2>/dev/null)"
if echo "$out" | grep -q "base=https://api.tokenfactory.nebius.com/v1"; then
  echo "ok    generic BASE_URL ignored"
else
  echo "FAIL  generic BASE_URL was used"
  failures=$((failures + 1))
fi

[ "$failures" -eq 0 ] && echo "all passed" || echo "$failures failed"
exit "$failures"
