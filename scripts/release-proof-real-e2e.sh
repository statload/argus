#!/usr/bin/env bash
# ADR 0038 acceptance: `argus-build verify --release <r>` against a REAL deployed app — a real `next build` of a copy
# of examples/next-trpc with the check route and page `argus-build setup --with-verify-route` generates (server bundle
# = node, browser bundle = web), real `next start`, real headless Chrome, a real Argus server and worker (separate
# processes, own database). Each case asserts the exit code and the part the probe names.
#
#   case         what is wrong                                         the probe must say
#   proven       nothing (maps uploaded by withArgus, DSN set)         exit 0, verdict proven, canary at the marker lines
#   no-maps      the build uploaded no source maps                     exit 1, node:symbols "no source maps were uploaded"
#   sdk-off      the app runs without ARGUS_DSN / ARGUS_BROWSER_DSN    exit 1, node:arrived (and web:arrived) "SDK is off"
#   wrong-release the probe asks for another release than the app's    exit 1, node:arrived: arrived as an ordinary issue
#                                                                      with the app's release (the server takes an error
#                                                                      as the canary only for the registered release)
#   split        DSN = Caddyfile.split's ingest listener in a real     exit 0 with the upload key alone; switch off:
#                Caddy (ARGUS_INGEST_PIPELINE=on, then off), ARGUS_URL exit 1 naming ARGUS_INGEST_PIPELINE=on
#                unreachable (needs CADDY or caddy on PATH)
#   plain-node   a Node service without Next.js: a plain `http` server  exit 0, the canary through handleVerifyRequest of
#                with examples/node-basic's @getargus/node, no route     @getargus/node, source line skipped with the reason;
#                file in --dir                                         without ARGUS_VERIFY=1 the path answers the app's 404
#   (PLAIN_NODE_ONLY=1 runs only this case: no Next.js build, no Chrome)
#
# Needs: Postgres on $PG_PORT (scripts/dev-pg.sh), Chrome, `cargo build --bin argus` (target/debug/argus), the SDKs
# built (pnpm --filter "./packages/*" build) and examples/next-trpc installed (pnpm install).
#   ARGUS_DEV_PG_PORT=54502 scripts/dev-pg.sh start
#   PG_PORT=54502 scripts/release-proof-real-e2e.sh
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$ROOT/target/debug:$PATH"
: "${PG_PORT:=54502}" "${ARGUS_PORT:=57910}" "${APP_PORT:=57911}" "${NODE_PORT:=57912}"
CHROME="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"
PGBIN="${PGBIN:-$(dirname "$(command -v psql 2>/dev/null || echo /opt/homebrew/opt/postgresql@18/bin/psql)")}"
RUN="$(date +%s)"
WORK="${PROOF_WORK:-$ROOT/.dev/release-proof-$RUN}"
# The copy sits two levels below the repository, as examples/next-trpc does, so its pnpm links resolve unchanged.
APP="$ROOT/.dev/proof-app-$RUN"
NODE_APP="$ROOT/.dev/proof-node-$RUN"
BUILD="node $ROOT/packages/build-tools/bin/argus-build.cjs"
mkdir -p "$WORK/data"
PIDS=()
cleanup() {
  for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done
  # The split case's Caddy runs below a subshell: stop it through its admin endpoint.
  [ -z "${C_ADMIN:-}" ] || "$CADDY" stop --address "localhost:$C_ADMIN" >/dev/null 2>&1 || true
  wait 2>/dev/null || true
  [ -n "${STARTED:-}" ] || return 0
  # next-server renames itself; make sure nothing of this run still holds its ports.
  for port in "$APP_PORT" "$ARGUS_PORT" "$NODE_PORT" "$((NODE_PORT + 1))"; do lsof -ti "tcp:$port" -sTCP:LISTEN 2>/dev/null | xargs kill 2>/dev/null || true; done
  rm -rf "$APP" "$NODE_APP"
}
trap cleanup EXIT
fail() { echo "FAIL: $*"; exit 1; }
for port in "$ARGUS_PORT" "$APP_PORT" "$NODE_PORT" "$((NODE_PORT + 1))"; do lsof -ti "tcp:$port" -sTCP:LISTEN > /dev/null 2>&1 && { echo "port $port is in use"; exit 1; }; done
[ -x "$ROOT/target/debug/argus" ] || fail "no target/debug/argus: run cargo build --bin argus"

DB="argus_proof_$RUN"
"$PGBIN/createdb" -h 127.0.0.1 -p "$PG_PORT" -U postgres "$DB"
export ARGUS_MIGRATE_DATABASE_URL="postgres://postgres@127.0.0.1:$PG_PORT/$DB" ARGUS_APP_DB_PASSWORD=argus_app_test
export ARGUS_DATABASE_URL="postgres://argus_app:argus_app_test@127.0.0.1:$PG_PORT/$DB" ARGUS_DATA_DIR="$WORK/data"
ARGUS_URL="http://127.0.0.1:$ARGUS_PORT"
argus migrate --set-app-password > "$WORK/migrate.log"
PROJECT="proof-$RUN"
argus bootstrap --project "$PROJECT" --public-url "$ARGUS_URL" --json > "$WORK/project.json"
val() { python3 -c "import json;print(json.load(open('$WORK/project.json'))['$1'])"; }
DSN="$(val dsn)"; UPLOAD_KEY="$(val upload_key)"; READ_KEY="$(val read_key)"

STARTED=1
ARGUS_BIND="127.0.0.1:$ARGUS_PORT" argus server > "$WORK/server.log" 2>&1 & PIDS+=($!)
argus worker > "$WORK/worker.log" 2>&1 & PIDS+=($!)
for _ in $(seq 1 50); do curl -fs -o /dev/null "$ARGUS_URL/health" && break; sleep 0.2; done
curl -fs -o /dev/null "$ARGUS_URL/health" || fail "argus server did not start"

echo "== copy of examples/next-trpc with the check route and page setup generates"
rsync -a --exclude .next --exclude dist-worker "$ROOT/examples/next-trpc/" "$APP/"
# shellcheck disable=SC2016  # JavaScript, not shell
ARGUS_TEMPLATES="$ROOT/packages/build-tools/src/setup/templates.ts" APP_DIR="$APP" node --input-type=module -e '
  import { mkdirSync, writeFileSync } from "node:fs";
  const t = await import(process.env.ARGUS_TEMPLATES);
  const app = process.env.APP_DIR;
  mkdirSync(`${app}/app/api/argus-verify`, { recursive: true });
  mkdirSync(`${app}/app/argus-verify`, { recursive: true });
  writeFileSync(`${app}/app/api/argus-verify/route.ts`, t.verifyRoute(true));
  writeFileSync(`${app}/app/argus-verify/page.tsx`, t.verifyPage());
  writeFileSync(`${app}/app/argus-verify/verify-client.tsx`, t.verifyClient());
' || fail "writing the check route"
# examples/next-trpc names its release in code (next-trpc@1.0.0); a deployed app takes it from ARGUS_RELEASE, which is
# what each case sets (server: register() reads ARGUS_RELEASE / ARGUS_ENVIRONMENT; browser: the <meta> tags of the layout).
sed -i.bak "s/, release: 'next-trpc@1.0.0', environment: 'e2e' }/ }/" "$APP/instrumentation.ts"
sed -i.bak "s/initClient({ release: 'next-trpc@1.0.0' })/initClient()/" "$APP/instrumentation-client.ts"
rm -f "$APP"/*.bak
if grep -q "next-trpc@1.0.0" "$APP/instrumentation.ts" "$APP/instrumentation-client.ts"; then fail "the copy still names a release in code"; fi

next_build() { # $1 = artifact set id, $2 = upload key ("" = no upload)
  (cd "$APP" && env ARGUS_URL="$ARGUS_URL" ARGUS_UPLOAD_KEY="$2" ARGUS_ARTIFACT_SET_ID="$1" \
    npx next build > "$WORK/next-build-$1.log" 2>&1) || { tail -30 "$WORK/next-build-$1.log"; fail "next build $1"; }
}
start_next() { # $1 = release, $2 = DSN ("" = SDK off: neither ARGUS_DSN nor ARGUS_BROWSER_DSN)
  [ -n "${NEXT_PID:-}" ] && { kill "$NEXT_PID" 2>/dev/null || true; wait "$NEXT_PID" 2>/dev/null || true; }
  lsof -ti "tcp:$APP_PORT" -sTCP:LISTEN 2>/dev/null | xargs kill 2>/dev/null || true
  (cd "$APP" && exec env ${2:+ARGUS_DSN="$2"} ${2:+ARGUS_BROWSER_DSN="$2"} ARGUS_RELEASE="$1" ARGUS_ENVIRONMENT=proof ARGUS_VERIFY=1 ARGUS_UPLOAD_KEY= \
    node node_modules/next/dist/bin/next start -p "$APP_PORT" > "$WORK/next-$1.log" 2>&1) & NEXT_PID=$!; PIDS+=("$NEXT_PID")
  for _ in $(seq 1 100); do curl -fs -o /dev/null "http://127.0.0.1:$APP_PORT/" && return 0; sleep 0.2; done
  fail "next start"
}
probe() { # $1 = case name, $2 = release, rest = flags; sets CODE
  local name="$1" release="$2"; shift 2
  set +e
  (cd "$WORK" && ARGUS_API_KEY="$READ_KEY" $BUILD verify --release "$release" --dir "$APP" --dsn "$DSN" --url "$ARGUS_URL" --project "$PROJECT" \
    --app-url "http://127.0.0.1:$APP_PORT" --work-dir "$WORK" --json "$@" > "$WORK/$name.json" 2> "$WORK/$name.err")
  CODE=$?
  set -e
  python3 - "$WORK/$name.json" <<'PY' | sed 's/^/   /'
import json, sys
r = json.load(open(sys.argv[1]))
for x in r["results"]:
    print(f'{x["status"]:4}  {x["id"]}: {x["detail"][:150]}')
print("verdict:", r["verdict"]["status"], r["verdict"]["missing"] and [m["id"] for m in r["verdict"]["missing"]])
PY
  echo "-- $name: exit $CODE"
}
expect_part() { # case, check id, wanted status, text the detail / cause / fix must contain ("" = any)
  python3 - "$WORK/$1.json" "$2" "$3" "$4" <<'PY' || fail "$1: $2"
import json, sys
r = json.load(open(sys.argv[1])); cid, want, text = sys.argv[2], sys.argv[3], sys.argv[4]
c = next((c for c in r["results"] if c["id"] == cid), None)
assert c, f"no {cid}: {[x['id'] for x in r['results']]}"
blob = " ".join(str(c.get(k, "")) for k in ("detail", "cause", "fix"))
assert c["status"] == want, f"{cid} is {c['status']}, wanted {want}: {blob}"
assert text in blob, f"{cid}: {text!r} not in {blob!r}"
print(f"   ok  {cid} {c['status']}: {blob[:160]}")
PY
}
expect_missing() { # case, check id: the verdict lists it
  python3 -c "import json,sys;r=json.load(open(sys.argv[1]));ids=[m['id'] for m in r['verdict']['missing']];assert sys.argv[2] in ids, ids" "$WORK/$1.json" "$2" || fail "$1: $2 not named as missing"
}

echo "== plain-node: a Node service without Next.js, the check through handleVerifyRequest of @getargus/node"
# examples/node-basic's dependencies (its @getargus/node is the workspace package, built); the service is a plain http
# server, one line for the check, its own 404 for everything else. No route file in --dir.
mkdir -p "$NODE_APP"
ln -s "$ROOT/examples/node-basic/node_modules" "$NODE_APP/node_modules"
cat > "$NODE_APP/server.mjs" <<'JS'
import http from 'node:http';
import { init, handleVerifyRequest } from '@getargus/node';
init(); // ARGUS_DSN, ARGUS_RELEASE, ARGUS_ENVIRONMENT
http.createServer((req, res) => {
  if (handleVerifyRequest(req, res)) return;
  res.statusCode = 404;
  res.end('not found');
}).listen(Number(process.env.PORT), '127.0.0.1');
JS
REL_NODE="node-basic@proof-$RUN"
start_node() { # $1 = port, $2 = ARGUS_VERIFY
  (cd "$NODE_APP" && exec env ARGUS_DSN="$DSN" ARGUS_RELEASE="$REL_NODE" ARGUS_ENVIRONMENT=proof ARGUS_VERIFY="$2" PORT="$1" \
    node server.mjs > "$WORK/plain-node-$1.log" 2>&1) & PIDS+=($!)
  for _ in $(seq 1 50); do curl -s -o /dev/null "http://127.0.0.1:$1/" && return 0; sleep 0.2; done
  fail "plain node service on $1"
}
start_node "$NODE_PORT" 1
start_node "$((NODE_PORT + 1))" ""
set +e
(cd "$WORK" && ARGUS_API_KEY="$READ_KEY" $BUILD verify --release "$REL_NODE" --dir "$NODE_APP" --dsn "$DSN" --url "$ARGUS_URL" --project "$PROJECT" \
  --platform node --app-url "http://127.0.0.1:$NODE_PORT" --work-dir "$WORK" --timeout 60 --json > "$WORK/plain-node.json" 2> "$WORK/plain-node.err")
CODE=$?
set -e
echo "-- plain-node: exit $CODE"
[ "$CODE" = 0 ] || { cat "$WORK/plain-node.json"; fail "plain-node: exit $CODE, wanted 0"; }
for id in dsn read-key ingest-key node:canary node:route node:arrived node:grouping node:release; do expect_part plain-node "$id" pass ""; done
expect_part plain-node node:symbols skip "handleVerifyRequest"
# The service has no traffic of its own here, and the canary is none: the server's state is no_traffic, not a failure.
expect_part plain-node monitoring:node skip "no_traffic"
# Without ARGUS_VERIFY=1 the check path is the app's own 404, and nothing is sent.
[ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$((NODE_PORT + 1))/api/argus-verify?nonce=argus-canary-0")" = 404 ] || fail "plain-node: the check answered without ARGUS_VERIFY=1"
if grep -qF "$READ_KEY" "$WORK/plain-node.json" "$WORK/plain-node.err"; then fail "plain-node: the read key was printed"; fi
[ -z "${PLAIN_NODE_ONLY:-}" ] || { echo "PASS plain-node only ($WORK)"; exit 0; }

echo "== build 1: withArgus uploads the build's source maps (browser + server)"
next_build "proof-$RUN" "$UPLOAD_KEY"
REL_OK="next-trpc@proof-$RUN"
start_next "$REL_OK" "$DSN"
# Some ordinary traffic of the release, so it is live with users (not only the canary).
for _ in 1 2 3; do curl -s -o /dev/null "http://127.0.0.1:$APP_PORT/" || true; done
echo "== proven"
probe proven "$REL_OK" --platform node,web --browser "$CHROME" --timeout 120
[ "$CODE" = 0 ] || fail "proven: exit $CODE, wanted 0 (see $WORK/proven.json)"
for id in dsn read-key ingest-key node:canary node:route node:arrived node:grouping node:release node:symbols web:canary web:browser web:arrived web:grouping web:release web:symbols; do expect_part proven "$id" pass ""; done
expect_part proven node:symbols pass "app/api/argus-verify/route.ts"
expect_part proven web:symbols pass "app/argus-verify/verify-client.tsx"

echo "== split (private dashboard): deploy/Caddyfile.split in a real Caddy in front of the server, the upload key alone"
# The DSN host is Caddy's public ingest listener (127.0.0.1 with Caddy's internal CA, which the probe's Node trusts
# through NODE_EXTRA_CA_CERTS); ARGUS_URL is the private hostname, unreachable from CI (here: a closed port). The app
# keeps sending to the server directly: the canary's arrival is the server's, whatever path it took.
CADDY="${CADDY:-$(command -v caddy || true)}"
if [ -x "$CADDY" ]; then
  : "${SPLIT_PORT_BASE:=57932}"
  C_HTTPS=$SPLIT_PORT_BASE C_HTTP=$((SPLIT_PORT_BASE + 1)) C_PRIV=$((SPLIT_PORT_BASE + 2)) C_ADMIN=$((SPLIT_PORT_BASE + 3)) CLOSED=$((SPLIT_PORT_BASE + 4))
  caddy_split() { # $1 = on | off: ARGUS_INGEST_PIPELINE
    env XDG_DATA_HOME="$WORK/caddy-data" XDG_CONFIG_HOME="$WORK/caddy-config" ARGUS_INGEST_DOMAIN=127.0.0.1 ARGUS_CADDY_TLS="tls internal" \
      ARGUS_HTTP_PORT="$C_HTTP" ARGUS_HTTPS_PORT="$C_HTTPS" ARGUS_PRIVATE_PORT="$C_PRIV" ARGUS_CADDY_ADMIN="localhost:$C_ADMIN" \
      ARGUS_CADDY_GLOBAL=skip_install_trust ARGUS_UPSTREAM="127.0.0.1:$ARGUS_PORT" ARGUS_INGEST_PIPELINE="$1" "$CADDY" "${@:2}"
  }
  caddy_split on run --config "$ROOT/deploy/Caddyfile.split" --adapter caddyfile > "$WORK/caddy.log" 2>&1 & PIDS+=($!)
  CA="$WORK/caddy-data/caddy/pki/authorities/local/root.crt"
  SPLIT_DSN="https://$(printf '%s' "$DSN" | sed -E 's|^https?://([^@]+)@.*|\1|')@127.0.0.1:$C_HTTPS"
  for _ in $(seq 1 100); do [ -s "$CA" ] && curl -fs -o /dev/null --cacert "$CA" "https://127.0.0.1:$C_HTTPS/health" && break; sleep 0.2; done
  curl -fs -o /dev/null --cacert "$CA" "https://127.0.0.1:$C_HTTPS/health" || { cat "$WORK/caddy.log"; fail "caddy (split) did not start"; }
  [ "$(curl -s -o /dev/null -w '%{http_code}' --cacert "$CA" "https://127.0.0.1:$C_HTTPS/api/v1/projects")" = 404 ] || fail "split: the ingest listener serves the read API"
  split_probe() { # $1 = case name
    set +e
    (cd "$WORK" && env -u ARGUS_API_KEY NODE_EXTRA_CA_CERTS="$CA" ARGUS_UPLOAD_KEY="$UPLOAD_KEY" ARGUS_URL="http://127.0.0.1:$CLOSED" ARGUS_PROJECT="$PROJECT" \
      $BUILD verify --release "$REL_OK" --dir "$APP" --dsn "$SPLIT_DSN" --platform node --app-url "http://127.0.0.1:$APP_PORT" --work-dir "$WORK" \
      --timeout 60 --json > "$WORK/$1.json" 2> "$WORK/$1.err")
    CODE=$?
    set -e
    echo "-- $1: exit $CODE"
  }
  split_probe split
  [ "$CODE" = 0 ] || { cat "$WORK/split.json"; fail "split: exit $CODE, wanted 0"; }
  for id in dsn read-key ingest-key node:canary node:arrived node:grouping node:release node:symbols monitoring:node; do expect_part split "$id" pass ""; done
  expect_part split read-key pass "the upload key (ARGUS_UPLOAD_KEY)"
  expect_part split dsn pass "the hints that need the read API are skipped"
  caddy_split off reload --config "$ROOT/deploy/Caddyfile.split" --adapter caddyfile --address "localhost:$C_ADMIN" > "$WORK/caddy-reload.log" 2>&1 || fail "caddy reload"
  split_probe split-off
  [ "$CODE" = 1 ] || fail "split-off: exit $CODE, wanted 1"
  expect_part split-off read-key fail "ARGUS_INGEST_PIPELINE=on"
  for c in split split-off; do if grep -qF "$UPLOAD_KEY" "$WORK/$c.json" "$WORK/$c.err"; then fail "$c: the upload key was printed"; fi; done
else
  echo "   not run: no caddy binary (CADDY=/path/to/caddy)"
fi

echo "== wrong-release (the same app, the probe asks for another release)"
probe wrong-release "next-trpc@other-$RUN" --platform node --timeout 60
[ "$CODE" = 1 ] || fail "wrong-release: exit $CODE, wanted 1"
expect_part wrong-release node:arrived fail "arrived as an ordinary issue"
expect_part wrong-release node:arrived fail "with release $REL_OK, not as the canary of next-trpc@other-$RUN"
expect_missing wrong-release node:arrived

echo "== sdk-off (the app runs without a DSN: the SDK is disabled)"
REL_OFF="next-trpc@off-$RUN"
start_next "$REL_OFF" ""
probe sdk-off "$REL_OFF" --platform node,web --browser "$CHROME" --timeout 30
[ "$CODE" = 1 ] || fail "sdk-off: exit $CODE, wanted 1"
expect_part sdk-off node:arrived fail "ARGUS_DSN unset"
expect_part sdk-off web:arrived fail "ARGUS_BROWSER_DSN unset"
expect_missing sdk-off node:arrived

echo "== build 2: no upload key, so no source maps reach Argus"
next_build "proof-nomaps-$RUN" ""
REL_NOMAPS="next-trpc@nomaps-$RUN"
start_next "$REL_NOMAPS" "$DSN"
probe no-maps "$REL_NOMAPS" --platform node --timeout 120
[ "$CODE" = 1 ] || fail "no-maps: exit $CODE, wanted 1"
expect_part no-maps node:arrived pass ""
expect_part no-maps node:grouping pass ""
expect_part no-maps node:symbols fail "no source maps were uploaded"
expect_missing no-maps node:symbols

# project.json is where bootstrap wrote the keys; every probe output must be free of the read key.
for c in proven wrong-release sdk-off no-maps; do if grep -qF "$READ_KEY" "$WORK/$c.json" "$WORK/$c.err"; then fail "$c: the read key was printed"; fi; done
echo "PASS ($WORK)"
