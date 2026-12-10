#!/bin/zsh
# Build, sign, upload to TestFlight and wait for App Store Connect to process
# each build. No prompts.
#   scripts/testflight.sh ["What to test" notes shown in the TestFlight app]
#   PLATFORMS=ios scripts/testflight.sh      (or mac; default: both)
#
# The same route as OpenGTD and Encore. iOS: the archive is unsigned (the App
# Manager API key can't use cloud signing); the export signs it with "Apple
# Distribution: Erling Owe" and the "Remote Zen App Store" profile. Mac: the
# archive is signed right away (the sandbox entitlements must be in it) with
# the same certificate and the "Remote Zen Mac App Store" profile; the export
# wraps it in a .pkg signed with the Mac Installer Distribution certificate.
# Certificates and profiles expire 2027-12-03. Uploads use the App Store
# Connect API key, and App Store Connect raises the build numbers itself.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
KEY_ID=FRUFPFAY36
ISSUER_ID=eaa4a5a5-03e8-4d54-a383-0e5b24c7f731
P8=$HOME/.appstoreconnect/private_keys/AuthKey_$KEY_ID.p8
TEAM=8PSP3GXSQA
BUNDLE_ID=no.erlingowe.remotezen
API=https://api.appstoreconnect.apple.com/v1
NOTES=${1:-}
PLATFORMS=(${=PLATFORMS:-ios mac})
B=apple/build

mkdir -p $B
[[ $B/asc-jwt -nt scripts/asc-jwt.swift ]] || xcrun swiftc -O scripts/asc-jwt.swift -o $B/asc-jwt 2>/dev/null
token() { $ROOT/$B/asc-jwt "$P8" "$KEY_ID" "$ISSUER_ID"; }
api() { curl -sf -H "Authorization: Bearer $(token)" "$@"; }

APP_ID=$(api "$API/apps?filter%5BbundleId%5D=$BUNDLE_ID" | python3 -c 'import json,sys;d=json.load(sys.stdin)["data"];print(d[0]["id"] if d else "")')
[[ -n $APP_ID ]] || { echo "No app for $BUNDLE_ID in App Store Connect: create it there first (Apps, +, New App; iOS and macOS)."; exit 1; }

echo "==> Building the Rust core"
scripts/build-core.sh > $B/core.log 2>&1 \
  || { tail -20 $B/core.log; echo "CORE BUILD FAILED ($B/core.log)"; exit 1; }
(cd apple && xcodegen -q)
STARTED=$(date -u +%Y-%m-%dT%H:%M:%S)

# upload <ios|mac>: archive, sign, upload, wait for processing, add notes.
upload() {
  local p=$1 asc_platform
  echo "==> $p: archiving"
  rm -rf "$B/RemoteZen-${p:?}.xcarchive" "$B/export-${p:?}"
  if [[ $p == ios ]]; then
    asc_platform=IOS
    xcodebuild -project apple/RemoteZen.xcodeproj -scheme RemoteZen -destination 'generic/platform=iOS' \
      -derivedDataPath $B/dd-archive-$p -archivePath $B/RemoteZen-$p.xcarchive CODE_SIGNING_ALLOWED=NO archive > $B/archive-$p.log 2>&1
  else
    asc_platform=MAC_OS
    xcodebuild -project apple/RemoteZen.xcodeproj -scheme RemoteZen -destination 'generic/platform=macOS' \
      -derivedDataPath $B/dd-archive-$p -archivePath $B/RemoteZen-$p.xcarchive CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY="Apple Distribution" \
      PROVISIONING_PROFILE_SPECIFIER="Remote Zen Mac App Store" DEVELOPMENT_TEAM=$TEAM archive > $B/archive-$p.log 2>&1
  fi || { grep -E "error:" $B/archive-$p.log | head -20; echo "ARCHIVE FAILED ($B/archive-$p.log)"; exit 1; }

  echo "==> $p: signing and uploading"
  xcodebuild -exportArchive -archivePath $B/RemoteZen-$p.xcarchive -exportPath $B/export-$p \
    -exportOptionsPlist apple/ExportOptions-$p.plist \
    -authenticationKeyPath "$P8" -authenticationKeyID "$KEY_ID" -authenticationKeyIssuerID "$ISSUER_ID" \
    > $B/export-$p.log 2>&1 \
    || { grep -iE "error" $B/export-$p.log | head -20; echo "UPLOAD FAILED ($B/export-$p.log)"; exit 1; }

  # xcodebuild says "Upload succeeded" even when processing fails later.
  echo "==> $p: waiting for App Store Connect processing"
  local STATE VERSION BUILD STATUS ERRORS
  for i in {1..80}; do
    STATE=$(api "$API/apps/$APP_ID/buildUploads?limit=10&sort=-uploadedDate" | python3 -c '
import json,sys
from datetime import datetime, timezone
platform = sys.argv[1]
started = datetime.fromisoformat(sys.argv[2]).replace(tzinfo=timezone.utc)
for u in json.load(sys.stdin)["data"]:
    a = u["attributes"]
    # Only this run'\''s upload: an older one of the platform may be listed before it appears.
    uploaded = a.get("uploadedDate") or a.get("createdDate")
    if a.get("platform") == platform and uploaded and datetime.fromisoformat(uploaded) >= started:
        s = a["state"]
        print(a["cfBundleShortVersionString"], a["cfBundleVersion"], s["state"], json.dumps(s["errors"]))
        break
else:
    print("? ? WAITING []")' $asc_platform "$STARTED") || STATE="? ? WAITING []"
    read -r VERSION BUILD STATUS ERRORS <<< "$STATE"
    case $STATUS in
      COMPLETE) break ;;
      FAILED) echo "PROCESSING FAILED for $p $VERSION ($BUILD): $ERRORS"; exit 1 ;;
      *) sleep 30 ;;
    esac
  done
  [[ $STATUS == COMPLETE ]] || { echo "Still processing after 40 min ($p $VERSION build $BUILD)"; exit 1; }

  if [[ -n $NOTES ]]; then
    local BUILD_ID LOC_ID METHOD
    BUILD_ID=$(api "$API/builds?filter%5Bapp%5D=$APP_ID&filter%5Bversion%5D=$BUILD&filter%5BpreReleaseVersion.version%5D=$VERSION&filter%5BpreReleaseVersion.platform%5D=$asc_platform" \
      | python3 -c 'import json,sys;print(json.load(sys.stdin)["data"][0]["id"])')
    # Apple may already have made an empty en-US localization: fill that in, else create one.
    LOC_ID=$(api "$API/builds/$BUILD_ID/betaBuildLocalizations" \
      | python3 -c 'import json,sys;print(next((l["id"] for l in json.load(sys.stdin)["data"] if l["attributes"]["locale"]=="en-US"),""))')
    python3 -c '
import json,sys
notes,build,loc=sys.argv[1:4]
if loc: d={"data":{"type":"betaBuildLocalizations","id":loc,"attributes":{"whatsNew":notes}}}
else: d={"data":{"type":"betaBuildLocalizations","attributes":{"locale":"en-US","whatsNew":notes},"relationships":{"build":{"data":{"type":"builds","id":build}}}}}
print(json.dumps(d))' "$NOTES" "$BUILD_ID" "$LOC_ID" > $B/notes-$p.json
    if [[ -n $LOC_ID ]]; then METHOD=(-X PATCH "$API/betaBuildLocalizations/$LOC_ID"); else METHOD=(-X POST "$API/betaBuildLocalizations"); fi
    api "${METHOD[@]}" -H "Content-Type: application/json" --data @$B/notes-$p.json >/dev/null \
      && echo "==> $p: added 'What to test' notes" || echo "($p: could not add notes)"
  fi
  echo "DONE: Remote Zen for $p $VERSION ($BUILD) is ready in TestFlight"
}

typeset -A pids
for p in $PLATFORMS; do ( upload $p ) & pid=$!; pids[$p]=$pid; done  # (a bare $! is stored literally)
failed=()
for p in $PLATFORMS; do wait ${pids[$p]} || failed+=($p); done
(( ${#failed} == 0 )) || { echo "FAILED: ${failed[*]}"; exit 1; }
