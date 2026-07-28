#!/usr/bin/env bash
# Reference Orange Polska "Mój Orange" operator script.
# Implements the cellctl operator-script plugin contract:
#   stdin:  unused
#   env:    CELLCTL_MSISDN, CELLCTL_OFFLINE_TOKEN
#   stdout: a JSON object matching operator_apis::AccountStatus
#   exit:   0 on success, non-zero on failure (stderr captured)
#
# This mirrors what the Rust `--operator orange` path does — useful as a
# smoke test against any change to the AccountStatus shape.

set -euo pipefail

: "${CELLCTL_MSISDN:?missing CELLCTL_MSISDN}"
: "${CELLCTL_OFFLINE_TOKEN:?missing CELLCTL_OFFLINE_TOKEN}"

API="https://apigateway-prd.orange.pl"
KEY="AkWwc1UIBmg049NurALAr7kUdKfgrsqF"
HEADERS=(
  -H "X-Api-Key: $KEY"
  -H "X-OPL-AppVersion: 5.142.1"
  -H "X-OPL-Platform: Android"
  -H "X-OPL-Device: 0000000000000000000000000000000000000000000000000000000000000000"
  -H "X-OPL-RequestSource: mobiapp"
  -H "Content-Type: application/json"
)

# Real offline_token / authentication_id values may contain `+`, `/`, `=`,
# which all carry meaning in a URL query string. Match the Rust path's
# `url_encode` by percent-encoding via `jq @uri` before substitution.
urlencode() { jq -nrR --arg s "$1" '$s | @uri'; }

# Step 1: authorize (caap, prompt=NONE) — exchange offline_token for code.
offline_enc=$(urlencode "$CELLCTL_OFFLINE_TOKEN")
auth_resp=$(curl -fsS -X POST "${HEADERS[@]}" \
  --data '{"DEVICE_NAME":"cellctl"}' \
  "$API/caap/caaptoken/v1/authorize?scope=openid+session+identity_customer&prompt=NONE&response_type=code&state=cellctl-state&nonce=cellctl-nonce&client_id=mobiapp&offline_token=${offline_enc}")

auth_code=$(printf '%s' "$auth_resp" | jq -r '.authenticationId')
auth_code_enc=$(urlencode "$auth_code")

# Step 2: trade code for access_token.
token_resp=$(curl -fsS -X POST "${HEADERS[@]}" \
  "$API/caap/caaptoken/v1/token?grant_type=execution_code&code=${auth_code_enc}&client_id=mobiapp&state=cellctl-state")

access_token=$(printf '%s' "$token_resp" | jq -r '.access_token')

# Step 3: account/status.
status=$(curl -fsS -H "Authorization: Bearer $access_token" "${HEADERS[@]}" \
  "$API/wia/api/v1/account/status/${CELLCTL_MSISDN}")

# Step 4: project the wire shape into AccountStatus.
printf '%s' "$status" | jq --arg msisdn "$CELLCTL_MSISDN" '
  {
    msisdn:    $msisdn,
    plan_name: .tariff,
    balance:   (.gc.value.amount // null),
    data:      ((.fractions.DATA.sum.amount // 0) * 1024 | floor),
    voice:     (.fractions.VOICE.sum.amount // null),
    sms:       (.fractions.SMS.sum.amount // null),
    expiry:    .accountExpiryDate,
    packages:  [(.vases // [])[] | { name: .name, description: .description, expiry: .expiryDate }]
  }
'
