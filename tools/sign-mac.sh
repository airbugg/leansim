#!/bin/bash
# Signs programs with a Developer ID certificate and has Apple notarize them, so that a Mac with company rules opens a
# download. tools/release.sh calls it only when these are set:
#   APPLE_CERTIFICATE            the "Developer ID Application" certificate and its key, a .p12 file in base64
#   APPLE_CERTIFICATE_PASSWORD   the password of that file
#   APPLE_NOTARY_KEY             an App Store Connect API key, the text of the .p8 file
#   APPLE_NOTARY_KEY_ID, APPLE_NOTARY_ISSUER   its two ids
# A program on its own can't carry Apple's ticket, so a Mac asks Apple about it the first time it opens.
set -euo pipefail

work=$(mktemp -d)
keychain="$work/sign.keychain-db"
security list-keychains -d user > "$work/keychains"
trap 'xargs security list-keychains -d user -s < "$work/keychains" || true; security delete-keychain "$keychain" 2>/dev/null || true; rm -rf "$work"' EXIT
password=$(openssl rand -hex 16)
printf %s "$APPLE_CERTIFICATE" | base64 --decode > "$work/certificate.p12"
printf %s "$APPLE_NOTARY_KEY" > "$work/key.p8"
security create-keychain -p "$password" "$keychain"
security unlock-keychain -p "$password" "$keychain"
security import "$work/certificate.p12" -k "$keychain" -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" > /dev/null
# codesign looks only in keychains on this list. The trap puts back the one from before.
xargs security list-keychains -d user -s "$keychain" < "$work/keychains"

for program in "$@"; do
  codesign --force --timestamp --options runtime --keychain "$keychain" -s "Developer ID Application" "$program"
  codesign --verify --strict "$program"
  ditto -c -k "$program" "$work/upload.zip"
  answer=$(xcrun notarytool submit "$work/upload.zip" --key "$work/key.p8" --key-id "$APPLE_NOTARY_KEY_ID" \
    --issuer "$APPLE_NOTARY_ISSUER" --wait --output-format json)
  echo "$answer"
  [ "$(jq -r .status <<< "$answer")" = Accepted ]
done
