#!/usr/bin/env bash
# Installs examples/rn-expo against the SDK packages of THIS checkout (they are not published):
# packs sdk-core, sdk-react-native, expo-observability and build-tools into .dev/tarballs and
# installs them into the example without changing its package.json.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
T="$ROOT/.dev/tarballs"; mkdir -p "$T"; rm -f "$T"/*.tgz
(cd "$ROOT" && pnpm --filter "@getargus/*" build >/dev/null)
for p in sdk-core sdk-react-native expo-observability build-tools; do (cd "$ROOT/packages/$p" && pnpm pack --pack-destination "$T" >/dev/null); done
cd "$ROOT/examples/rn-expo"
cp package.json "$T/package.json.orig"
trap 'cp "$T/package.json.orig" package.json' EXIT
python3 - "$T" <<'PY'
import json, sys
import glob, os
# Tarballs are named after the package and its current version: pick them up by pattern.
def tgz(name):
    found = sorted(glob.glob(os.path.join(sys.argv[1], "getargus-" + name + "-*.tgz")))
    if not found:
        raise SystemExit("no packed tarball for @getargus/" + name)
    return "file:" + found[-1]
d = json.load(open("package.json"))
d["dependencies"].update({"@getargus/expo": tgz("expo"), "@getargus/react-native": tgz("react-native"), "@getargus/core": tgz("core")})
d["devDependencies"]["@getargus/build-tools"] = tgz("build-tools")
d["overrides"] = {"@getargus/core": tgz("core")}
json.dump(d, open("package.json", "w"), indent=2)
PY
rm -rf node_modules/@getargus package-lock.json
npm install --no-audit --no-fund --no-package-lock
echo "example installed against local SDK tarballs"
