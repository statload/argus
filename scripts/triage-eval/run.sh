#!/usr/bin/env bash
# Triage evaluation (P4 G14, docs/adr/0036): the production triage engine over the recorded cases
# in scripts/triage-eval/cases, scored right / wrong direction / vague, with evidence accuracy,
# rounds, tokens, cost and time.
#
#   scripts/triage-eval/run.sh                 # deterministic stub analyst, no key, no network
#   scripts/triage-eval/run.sh anthropic       # the real provider; reads ARGUS_TRIAGE_ANTHROPIC_API_KEY
#                                              # (+ ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID for a key that is
#                                              # not scoped to a workspace) from the environment
#
# Extra arguments go to `argus triage-eval` (--case <id>, --model <id>, --max-total-usd <n>, --out <file>).
# The whole run is capped at --max-total-usd (default 5): every model call reserves its worst case
# against that cap first, exactly as a project's monthly budget does. The report goes to
# target/triage-eval/<provider>-<time>.json; the Markdown scorecard to stdout.
#
# Re-recording the cases (after a change to what Argus serves):
#   ARGUS_TEST_PG=postgres://… ARGUS_TRIAGE_EVAL_RECORD=1 cargo test -p argus-e2e --test triage_eval
# The ground truth is in scripts/triage-eval/truth/<id>.json; the cases are generated from it.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
PROVIDER="${1:-stub}"
if [ "$#" -gt 0 ]; then shift; fi
case "$PROVIDER" in
  stub|anthropic) ;;
  *) echo "usage: $0 [stub|anthropic] [argus triage-eval options]" >&2; exit 2 ;;
esac
if [ "$PROVIDER" = anthropic ] && [ -z "${ARGUS_TRIAGE_ANTHROPIC_API_KEY:-}" ]; then
  echo "ARGUS_TRIAGE_ANTHROPIC_API_KEY is not set" >&2
  exit 2
fi
mkdir -p "$ROOT/target/triage-eval"
OUT="$ROOT/target/triage-eval/$PROVIDER-$(date -u +%Y%m%dT%H%M%SZ).json"
cd "$ROOT"
cargo run --quiet -p argus-cli -- triage-eval --cases scripts/triage-eval/cases --provider "$PROVIDER" --out "$OUT" "$@"
echo "report: $OUT" >&2
