#!/bin/bash
# Run in an isolated copy on the paired Mac. Never target the installed app for a build.
set -euo pipefail
umask 077
cd "$(dirname "$0")"
test ! -e SSHCheck.xcodeproj
printf '{}\n' > SSHCheck.xctestplan
xcodegen generate
plutil -convert json -o - SSHCheck.xcodeproj/project.pbxproj | python3 -c '
import sys, json, uuid
objects=json.load(sys.stdin)["objects"]
test,=[k for k,o in objects.items() if o["isa"]=="PBXNativeTarget" and o["name"]=="SSHCheck"]
plan={
    "version":1,
    "configurations":[{"id":str(uuid.uuid4()).upper(), "name":"Local", "options":{}}],
    "defaultOptions":{
        "codeCoverage":False, "testTimeoutsEnabled":True, "preferredScreenCaptureFormat":"screenshots",
        "systemAttachmentLifetime":"keepNever", "userAttachmentLifetime":"keepNever"
    },
    "testTargets":[{"target":{"containerPath":"container:SSHCheck.xcodeproj", "identifier":test, "name":"SSHCheck"}, "parallelizable":False}]
}
with open("SSHCheck.xctestplan", "w") as out:
    json.dump(plan,out)
'
grep -q 'SSHCheck.xctestplan' SSHCheck.xcodeproj/xcshareddata/xcschemes/SSHCheck.xcscheme
