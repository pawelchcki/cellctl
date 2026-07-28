#!/usr/bin/env bash
# Reference Play24 operator script.
# Implements the cellctl operator-script plugin contract:
#   env:    CELLCTL_USER_ID, CELLCTL_COOKIES, optional CELLCTL_MSISDN
#   stdout: a JSON object matching operator_apis::AccountStatus
#
# CELLCTL_COOKIES accepts either:
#   "JSID;XSRF[;ROUTE]"  (short form, same as the cellctl Rust path)
#   "JSESSIONID=...; XSRF-TOKEN=...; ROUTEID=..."  (raw cookie header)

set -euo pipefail

: "${CELLCTL_USER_ID:?missing CELLCTL_USER_ID}"
: "${CELLCTL_COOKIES:?missing CELLCTL_COOKIES}"

API="https://play24-cloud.play.pl"

# Return the value of cookie $2 from a "name=value; name2=value2" header $1.
# Splits on ';', trims, matches the key exactly, and returns everything after
# the first '=' — so a value that itself contains '=' (base64 padding) is kept
# whole. Mirrors the Rust `parse_play24_cookies` keyed parse.
cookie_val() {
  printf '%s' "$1" | tr ';' '\n' | while IFS= read -r part; do
    part="${part#"${part%%[![:space:]]*}"}"   # left-trim whitespace
    case "$part" in
      "$2="*) printf '%s' "${part#*=}"; break ;;
    esac
  done
}

# Normalize cookies into a Cookie: header string. Treat the input as the raw
# header form only when BOTH JSESSIONID and XSRF-TOKEN keys are present — the
# same discriminator the Rust path uses. A bare `== *=*` test misfires on a
# short-form value whose opaque cookie body ends in base64 '=' padding.
JSID=$(cookie_val "$CELLCTL_COOKIES" JSESSIONID || true)
XSRF=$(cookie_val "$CELLCTL_COOKIES" XSRF-TOKEN || true)
if [[ -n "$JSID" && -n "$XSRF" ]]; then
  COOKIE_HEADER="$CELLCTL_COOKIES"
else
  IFS=';' read -r JSID XSRF ROUTE <<<"$CELLCTL_COOKIES"
  COOKIE_HEADER="JSESSIONID=${JSID}; XSRF-TOKEN=${XSRF}"
  if [[ -n "${ROUTE:-}" ]]; then
    COOKIE_HEADER+="; ROUTEID=${ROUTE}"
  fi
fi

resp=$(curl -fsS -X POST \
  -H "Content-Type: application/json" \
  -H "Accept: application/json" \
  -H "Cookie: $COOKIE_HEADER" \
  -H "X-XSRF-TOKEN: $XSRF" \
  --data '{"serviceKind":"VOICE","serviceType":"PREPAID"}' \
  "$API/cloud/play24/gateway/ms-balances/v3/balances/${CELLCTL_USER_ID}/main")

# Map ms-balances/main → AccountStatus. Numbers come out of jq as floats; the
# Rust DTO accepts Option<u64>/Option<i64> so cast back via `floor`.
printf '%s' "$resp" | jq --arg msisdn "${CELLCTL_MSISDN:-}" '
  def first_by(t): [.balances[] | select(.type == t)] | first;
  def value(b): (b.value.current // 0);
  {
    # `Option<String>` on the Rust side: empty CELLCTL_MSISDN must serialize
    # as null, not "" — otherwise the Rust DTO sees Some("") instead of None.
    msisdn:    (if $msisdn == "" then null else $msisdn end),
    plan_name: (first_by("MINUTES").name // null),
    balance:   ((.main.value.current // 0) * 100 | floor),
    data:      ( ( (first_by("INTERNET_PL").value.current // 0)
                   * (if (first_by("INTERNET_PL").value.unit // "GB") == "GB"
                      then 1073741824
                      elif (first_by("INTERNET_PL").value.unit // "GB") == "MB"
                      then 1048576
                      else 1024 end)
                 ) | floor ),
    voice:     ((value(first_by("MINUTES")) * 60) | floor),
    sms:       (value(first_by("SMS_MMS")) | floor),
    expiry:    ([(.balances[].expiresAt // empty)] | sort | last),
    packages:  [.balances[] | { name: .name, description: .description, expiry: .expiresAt }]
  }
'
