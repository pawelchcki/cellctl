#!/usr/bin/env bash
# Reference E3 operator script — illustrates the "scrape an HTML portal"
# case the script-plugin path exists for.
#
# E3 (Polish prepaid MVNO) doesn't ship a documented JSON API. The user-
# facing way to read your balance is to log into https://e3.pl/ekonto and
# scrape the dashboard. This script is illustrative only — replace the URL,
# selectors, and credential plumbing with whatever your portal exposes.
#
# Contract:
#   env:    CELLCTL_MSISDN
#           CELLCTL_ARG_USER, CELLCTL_ARG_PASS  (passed via `--arg KEY=VALUE`)
#   stdout: AccountStatus JSON
#
# Usage:
#   cellctl operator status --operator script:e3 \
#     --msisdn 48xxxxxxxxx --arg USER=joe --arg PASS=hunter2

set -euo pipefail

: "${CELLCTL_MSISDN:?missing CELLCTL_MSISDN}"
: "${CELLCTL_ARG_USER:?missing --arg USER=...}"
: "${CELLCTL_ARG_PASS:?missing --arg PASS=...}"

PORTAL="https://example-portal.invalid"
COOKIES=$(mktemp)
trap 'rm -f "$COOKIES"' EXIT

# Step 1: log in (form post). Real portals usually need a CSRF token grab
# first; left as an exercise.
curl -fsS -c "$COOKIES" \
  --data-urlencode "username=$CELLCTL_ARG_USER" \
  --data-urlencode "password=$CELLCTL_ARG_PASS" \
  "$PORTAL/login" >/dev/null

# Step 2: pull the dashboard HTML.
html=$(curl -fsS -b "$COOKIES" "$PORTAL/dashboard")

# Step 3: scrape. Pretend the portal renders balances as `<dd id="...">...</dd>`.
balance_pln=$(printf '%s' "$html" | grep -oP '(?<=<dd id="balance">)[0-9.]+(?=</dd>)' || echo 0)
data_mb=$(printf '%s' "$html" | grep -oP '(?<=<dd id="data-mb">)[0-9]+(?=</dd>)' || echo 0)
voice_min=$(printf '%s' "$html" | grep -oP '(?<=<dd id="voice-min">)[0-9]+(?=</dd>)' || echo 0)
expiry=$(printf '%s' "$html" | grep -oP '(?<=<dd id="expiry">)[^<]+(?=</dd>)' || echo "")

jq -n \
  --arg msisdn "$CELLCTL_MSISDN" \
  --arg expiry "$expiry" \
  --argjson balance_grosze $(awk -v p="$balance_pln" 'BEGIN{printf "%.0f", p*100}') \
  --argjson data_bytes $(( data_mb * 1024 * 1024 )) \
  --argjson voice_seconds $(( voice_min * 60 )) '
  {
    msisdn:    $msisdn,
    plan_name: "E3 prepaid",
    balance:   $balance_grosze,
    data:      $data_bytes,
    voice:     $voice_seconds,
    expiry:    (if $expiry == "" then null else $expiry end),
    packages:  []
  }
'
