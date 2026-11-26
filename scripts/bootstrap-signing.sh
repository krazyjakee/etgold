#!/usr/bin/env bash
# Generate Apple Developer ID Application signing certificate for ETGold's macOS
# DMG CI and print or upload secrets (ported from daccord's scripts/bootstrap-signing.sh).
#
# Run once on a Mac with `fastlane` and `openssl` installed (and `gh` if uploading
# directly to GitHub Actions).
#
# Usage:
#   ASC_ISSUER_ID=<uuid> APPLE_TEAM_ID=<10char> \
#     scripts/bootstrap-signing.sh /path/to/AuthKey_XXXXXXXXXX.p8
set -euo pipefail

P8="${1:?usage: bootstrap-signing.sh /path/to/AuthKey_XXXX.p8}"
: "${ASC_ISSUER_ID:?set ASC_ISSUER_ID (App Store Connect -> Users and Access -> Integrations)}"
: "${APPLE_TEAM_ID:?set APPLE_TEAM_ID (10-char Apple Developer team id)}"
ASC_KEY_ID="${ASC_KEY_ID:-$(basename "$P8" | sed -E 's/^AuthKey_([A-Za-z0-9]+)\.p8$/\1/')}"
REPO="${GH_REPO:-krazyjakee/etgold}"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
cd "$WORK"
CERT_PW="$(openssl rand -base64 18)"

KEY_JSON="$WORK/asc_key.json"
python3 - "$P8" "$ASC_KEY_ID" "$ASC_ISSUER_ID" > "$KEY_JSON" <<'PY'
import json, sys
p8, key_id, issuer = sys.argv[1], sys.argv[2], sys.argv[3]
print(json.dumps({
    "key_id": key_id,
    "issuer_id": issuer,
    "key": open(p8).read(),
    "duration": 1200,
    "in_house": False,
}))
PY

echo "==> Exporting Developer ID Application certificate (.p12)"
fastlane run cert \
  api_key_path:"$KEY_JSON" \
  type:"developer_id_application" \
  platform:"macos" \
  team_id:"$APPLE_TEAM_ID" \
  output_path:"$WORK" \
  generate_apple_certs:true >/dev/null

RAW_P12="$(ls -t "$WORK"/*.p12 | head -1)"
openssl pkcs12 -in "$RAW_P12" -nodes -passin pass: -out "$WORK/developer_id.pem" 2>/dev/null
CERT_PW="$CERT_PW" openssl pkcs12 -export -in "$WORK/developer_id.pem" -out "$WORK/developer_id.p12" \
  -passout env:CERT_PW -name "developer_id"
rm -f "$RAW_P12" "$WORK/developer_id.pem"

b64() { base64 < "$1" | tr -d '\n'; }

if command -v gh >/dev/null 2>&1 && [[ -z "${ETGOLD_DRY_RUN:-}" ]]; then
  set_secret() {
    echo "    - $1"
    printf '%s' "$2" | gh secret set "$1" --repo "$REPO" >/dev/null
  }
  echo "==> Setting secrets on $REPO via gh"
  set_secret ASC_KEY_ID            "$ASC_KEY_ID"
  set_secret ASC_ISSUER_ID         "$ASC_ISSUER_ID"
  set_secret ASC_KEY_P8_BASE64     "$(b64 "$P8")"
  set_secret APPLE_TEAM_ID         "$APPLE_TEAM_ID"
  set_secret CERT_P12_PASSWORD     "$CERT_PW"
  set_secret DEVELOPER_ID_CERT_P12 "$(b64 "$WORK/developer_id.p12")"
  echo "==> Done. All macOS Developer ID secrets set on $REPO."
else
  echo "==> Exported Developer ID .p12 in $WORK (set secrets manually in Gitea/GitHub Actions):"
  echo "    ASC_KEY_ID=$ASC_KEY_ID"
  echo "    ASC_ISSUER_ID=$ASC_ISSUER_ID"
  echo "    APPLE_TEAM_ID=$APPLE_TEAM_ID"
  echo "    (Copy CERT_P12_PASSWORD, ASC_KEY_P8_BASE64, and DEVELOPER_ID_CERT_P12 into repository secrets.)"
fi
