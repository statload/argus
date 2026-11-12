#!/usr/bin/env bash
# Rebuilds the JS source map fixture and records the real generated stack.
set -euo pipefail
cd "$(dirname "$0")"
ESBUILD="$(find ../../node_modules/.pnpm -path '*esbuild/bin/esbuild' | head -1)"
rm -rf dist && mkdir dist
"$ESBUILD" src/app.ts --bundle --minify --sourcemap --sources-content=true --format=iife --target=es2020 --outfile=dist/app.min.js
# The checkout path is replaced so the committed fixture does not carry a local user name.
node dist/app.min.js | sed "s#$(cd ../.. && pwd)/#/work/argus/#g" > dist/stack.json
cat dist/stack.json
