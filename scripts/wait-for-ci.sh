#!/usr/bin/env bash
# wait-for-ci.sh — wait for a PR's CI checks, failing fast on the first failure.
#
# usage: wait-for-ci.sh <pr-number> [owner/repo]
# env:   CI_POLL_INTERVAL  seconds between polls (default 15)
#        CI_MAX_WAIT       give up after this many seconds (default 3600)
# exit:  0 = all checks green
#        1 = a check failed (exits immediately, without waiting for other jobs)
#        2 = usage error, gh error, or timeout
set -u

PR="${1:?usage: wait-for-ci.sh <pr-number> [owner/repo]}"
REPO="${2:-araex/borrow-checker}"
INTERVAL="${CI_POLL_INTERVAL:-15}"
MAX_WAIT="${CI_MAX_WAIT:-3600}"

start=$SECONDS
while true; do
  out=$(gh pr checks "$PR" --repo "$REPO" 2>&1)
  rc=$?
  case $rc in
    0)
      echo "$out"
      echo "wait-for-ci: all checks green for PR #$PR"
      exit 0
      ;;
    1)
      if echo "$out" | grep -q $'\tfail\t'; then
        echo "$out"
        echo "wait-for-ci: check failure on PR #$PR — failing fast, not waiting for remaining jobs"
        exit 1
      fi
      echo "$out" >&2
      echo "wait-for-ci: 'gh pr checks' exited 1 without a failing check row — treating as gh error" >&2
      exit 2
      ;;
    8)
      # checks pending or not yet reported — keep waiting
      ;;
    *)
      echo "$out" >&2
      echo "wait-for-ci: unexpected 'gh pr checks' exit code $rc" >&2
      exit 2
      ;;
  esac
  if [ $((SECONDS - start)) -ge "$MAX_WAIT" ]; then
    echo "wait-for-ci: timed out after ${MAX_WAIT}s waiting for PR #$PR checks" >&2
    exit 2
  fi
  sleep "$INTERVAL"
done
