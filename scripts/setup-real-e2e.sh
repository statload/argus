#!/usr/bin/env bash
# G2 / G19 acceptance: discover → setup → verify on a CLEAN app, against a REAL Argus.
#
# Copies examples/setup-next-trpc (Next.js + tRPC + BullMQ, no Argus in it) to a work directory,
# installs it, and from then on uses nothing but `argus-build`:
#   discover   finds the app, its entry points (none connected), tRPC procedures and the worker;
#   setup      installs the SDKs (packed from this checkout: the version on main is not on npm yet) and applies
#              its edits non-interactively; a second run must change nothing;
#   next build with ARGUS_URL + ARGUS_UPLOAD_KEY: withArgus uploads the build's own source maps;
#   verify     sends a labelled test error, calls the check route and page setup generated (headless
#              Chrome), and checks arrival, release, the original source line of each error and the
#              browser → server trace. --expect adds the app's own tRPC and BullMQ failures.
# Then `setup --undo` must restore every file setup touched byte for byte.
#
# Needs: a running Argus (`argus all`) with its database env for `argus bootstrap`, Redis, Chrome,
# npm with registry access (the example's own dependencies).
#   ARGUS_DEV_PG_PORT=54455 scripts/dev-pg.sh start; export ARGUS_MIGRATE_DATABASE_URL=… ARGUS_DATABASE_URL=…
#   ARGUS_BIND=127.0.0.1:8791 argus all &      redis-server --port 6391 --save "" &
#   ARGUS_URL=http://127.0.0.1:8791 REDIS_PORT=6391 scripts/setup-real-e2e.sh
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$ROOT/target/debug:$PATH"
: "${ARGUS_URL:=http://127.0.0.1:8791}" "${REDIS_PORT:=6391}" "${APP_PORT:=3311}"
CHROME="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"
RUN="$(date +%s)"
WORK="${SETUP_WORK:-$ROOT/.dev/setup-$RUN}"
APP="$WORK/app"
BUILD="node $ROOT/packages/build-tools/bin/argus-build.cjs"
[ -e "$WORK/app" ] && { echo "$WORK exists; use a new SETUP_WORK"; exit 1; }
mkdir -p "$WORK/tgz"
fail() { echo "FAIL: $*"; exit 1; }

argus bootstrap --project "setup-$RUN" --public-url "$ARGUS_URL" --json > "$WORK/project.json"
val() { python3 -c "import json,sys;print(json.load(open('$WORK/project.json'))['$1'])"; }
export ARGUS_DSN="$(val dsn)" ARGUS_UPLOAD_KEY="$(val upload_key)" ARGUS_API_KEY="$(val read_key)" ARGUS_PROJECT="setup-$RUN" ARGUS_URL

echo "== build and pack the SDKs from this checkout"
(cd "$ROOT" && pnpm --filter "./packages/*" build > "$WORK/sdk-build.log" 2>&1) || { tail -20 "$WORK/sdk-build.log"; fail "SDK build"; }
for p in sdk-core sdk-node sdk-browser build-tools; do (cd "$ROOT/packages/$p" && pnpm pack --pack-destination "$WORK/tgz" > /dev/null); done
ls "$WORK/tgz"

echo "== clean copy of examples/setup-next-trpc"
rsync -a --exclude node_modules --exclude .next "$ROOT/examples/setup-next-trpc/" "$APP/"
if grep -rq "getargus" "$APP"; then fail "the example is not clean: it mentions @getargus"; fi
(cd "$APP" && npm install --no-audit --no-fund > "$WORK/npm-install.log" 2>&1) || { tail -20 "$WORK/npm-install.log"; fail "npm install"; }
rsync -a --exclude node_modules "$APP/" "$WORK/before/"

echo "== discover (before)"
(cd "$APP" && $BUILD discover > "$WORK/discover-before.txt" && $BUILD discover --json > "$WORK/discover-before.json")
python3 - "$WORK/discover-before.json" <<'PY'
import json, sys
a = json.load(open(sys.argv[1]))["apps"][0]
eps = {e["id"]: e["connected"] for e in a["entryPoints"]}
assert set(eps.values()) == {"no"}, f"a clean app has nothing connected: {eps}"
assert {"next:server", "next:browser", "process:worker/index.ts"} <= set(eps), eps
assert a["trpc"]["procedureCount"]["mutation"] == 1 and a["bullmq"]["workers"], "tRPC / BullMQ not found"
assert any(f["procedure"] == "offer.create" and f["guess"] for f in a["flowSuggestions"]), a["flowSuggestions"]
print("  before:", eps)
PY

echo "== setup (non-interactive)"
(cd "$APP" && $BUILD setup --yes --with-verify-route --packages-from "$WORK/tgz" > "$WORK/setup.log" 2>&1) || { cat "$WORK/setup.log"; fail "setup"; }
grep -E '^(created|modified|installed)' "$WORK/setup.log" | sed 's/^/  /'
(cd "$APP" && $BUILD setup --dry-run --with-verify-route > "$WORK/setup-again.log")
grep -q '^Nothing to change' "$WORK/setup-again.log" || { cat "$WORK/setup-again.log"; fail "a second setup run would change something"; }
echo "  second run: nothing to change"
(cd "$APP" && $BUILD discover --json > "$WORK/discover-after.json")
python3 - "$WORK/discover-after.json" <<'PY'
import json, sys
a = json.load(open(sys.argv[1]))["apps"][0]
eps = {e["id"]: e["connected"] for e in a["entryPoints"]}
assert set(eps.values()) == {"yes"}, f"after setup every entry point is connected: {eps}"
assert a["argus"]["artifactUpload"]["state"] == "present", a["argus"]["artifactUpload"]
assert all(w["instrumentWorker"] and w["wrapProcessor"] for w in a["bullmq"]["workers"]), a["bullmq"]["workers"]
assert any(x["onError"] == "argus" for x in a["trpc"]["adapters"]), a["trpc"]["adapters"]
assert not a["gaps"] or all(g["severity"] != "high" for g in a["gaps"]), a["gaps"]
print("  after: ", eps)
PY

echo "== next build (uploads the build's source maps)"
(cd "$APP" && ARGUS_RELEASE="setup-next-trpc@1.0.0" npx next build > "$WORK/next-build.log" 2>&1) || { tail -30 "$WORK/next-build.log"; fail "next build"; }
grep -i "argus" "$WORK/next-build.log" | sed 's/^/  /' | head -5
INGEST_KEY="$(python3 -c "import os,re;print(re.sub(r'^https?://([^@]+)@.*$', r'\1', os.environ['ARGUS_DSN']))")"
if grep -rqF "$INGEST_KEY" "$APP/.next/static"; then fail "the DSN was inlined into the client bundle (the runtime DSN path should keep it out)"; fi
if grep -rqF "$ARGUS_UPLOAD_KEY" "$APP/.next"; then fail "the upload key is in the build output"; fi

echo "== run the app and the worker"
cd "$APP"
ARGUS_BROWSER_DSN="$ARGUS_DSN" ARGUS_RELEASE="setup-next-trpc@1.0.0" ARGUS_ENVIRONMENT=setup-e2e ARGUS_VERIFY=1 ARGUS_UPLOAD_KEY= \
  node node_modules/next/dist/bin/next start -p "$APP_PORT" > "$WORK/next.log" 2>&1 &
NEXT_PID=$!
ARGUS_RELEASE="worker@1.0.0" ARGUS_UPLOAD_KEY= QUEUE_NAME="mail-$RUN" node worker/index.ts > "$WORK/worker.log" 2>&1 &
WORKER_PID=$!
trap 'kill $NEXT_PID $WORKER_PID 2>/dev/null || true' EXIT
for _ in $(seq 1 75); do curl -fs -o /dev/null "http://127.0.0.1:$APP_PORT/" && break; sleep 0.2; done
# The app's own business failure: a tRPC mutation that throws below the procedure.
curl -s -o "$WORK/trpc.json" -X POST -H 'content-type: application/json' -d '{"listingId":"L-1","amount":120}' "http://127.0.0.1:$APP_PORT/api/trpc/offer.create"
grep -q INTERNAL_SERVER_ERROR "$WORK/trpc.json" || { cat "$WORK/trpc.json"; fail "offer.create did not fail"; }

line() { grep -n "$2" "$1" | head -1 | cut -d: -f1; }
OFFER_LINE="$(line server/offer.ts 'offer ledger rejected')"
MAIL_LINE="$(line worker/mail.ts 'smtp relay refused')"

echo "== verify"
set +e
ARGUS_RELEASE=setup-verify@1 $BUILD verify --app-url "http://127.0.0.1:$APP_PORT" --browser "$CHROME" --work-dir "$WORK" \
  --expect "offer ledger rejected@server/offer.ts:$OFFER_LINE" --expect "smtp relay refused@worker/mail.ts:$MAIL_LINE" | tee "$WORK/verify.txt"
VERIFY=${PIPESTATUS[0]}
set -e
kill $NEXT_PID $WORKER_PID 2>/dev/null || true
wait $NEXT_PID $WORKER_PID 2>/dev/null || true
[ "$VERIFY" = 0 ] || fail "verify reported failures"

echo "== undo"
$BUILD setup --undo > "$WORK/undo.log"
sed 's/^/  /' "$WORK/undo.log"
if ! diff -r -x node_modules -x .next -x next-env.d.ts -x '*.tsbuildinfo' "$WORK/before" "$APP" > "$WORK/undo.diff"; then cat "$WORK/undo.diff"; fail "undo did not restore the app"; fi
echo "  every file setup touched is back as it was (package.json and package-lock.json included)"
echo "PASS ($WORK)"
