#!/usr/bin/env bash
# Installs examples/rn-expo against the SDK packages of THIS checkout (they are not published):
# packs sdk-core, sdk-react-native, expo-observability and build-tools into .dev/tarballs and
# installs them into the example without changing its package.json.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
T="$ROOT/.dev/tarballs"; mkdir -p "$T"; rm -f "$T"/*.tgz
(cd "$ROOT" && pnpm --filter "@argus-sdk/*" build >/dev/null)
for p in sdk-core sdk-react-native expo-observability build-tools; do (cd "$ROOT/packages/$p" && pnpm pack --pack-destination "$T" >/dev/null); done
cd "$ROOT/examples/rn-expo"
cp package.json "$T/package.json.orig"
trap 'cp "$T/package.json.orig" package.json' EXIT
python3 - "$T" <<'PY'
import json, sys
t = "file:" + sys.argv[1] + "/"
d = json.load(open("package.json"))
d["dependencies"].update({"@argus-sdk/expo": t + "argus-sdk-expo-0.1.0.tgz", "@argus-sdk/react-native": t + "argus-sdk-react-native-0.1.0.tgz", "@argus-sdk/core": t + "argus-sdk-core-0.1.0.tgz"})
d["devDependencies"]["@argus-sdk/build-tools"] = t + "argus-sdk-build-tools-0.1.0.tgz"
d["overrides"] = {"@argus-sdk/core": t + "argus-sdk-core-0.1.0.tgz"}
json.dump(d, open("package.json", "w"), indent=2)
PY
rm -rf node_modules/@argus-sdk package-lock.json
npm install --no-audit --no-fund --no-package-lock
echo "example installed against local SDK tarballs"
