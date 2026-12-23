#!/bin/bash
set -euo pipefail

: "${SIGNING_CERTIFICATE:?Missing OMNIWM_CONNECT_SIGNING_CERTIFICATE}"
: "${SIGNING_PASSWORD:?Missing OMNIWM_CONNECT_SIGNING_CERTIFICATE_PASSWORD}"
umask 077
keys=$(mktemp -d)
trap 'rm -f "$keys/signing.p12" "$keys/password"; rmdir "$keys"' EXIT
printf '%s' "$SIGNING_CERTIFICATE" | base64 -D > "$keys/signing.p12"
printf '%s' "$SIGNING_PASSWORD" > "$keys/password"
unset SIGNING_CERTIFICATE SIGNING_PASSWORD

cd target/package
sign() {
    rcodesign sign --p12-file "$keys/signing.p12" --p12-password-file "$keys/password" \
        --timestamp-url none --binary-identifier "$2" "$1"
    codesign --verify --strict "$1"
    codesign -d --verbose=4 "$1" 2>&1 | grep -Fx "Identifier=$2"
}

sign omniwm-connect-daemon co.myrt.omniwm-connect
sign omniwm-connect/omniwm-connect co.myrt.omniwm-connect.provider
sign "OmniWM Connect.app" co.myrt.omniwm-connect.notifications
