#!/usr/bin/env bash
# Cloudflare side of the split Argus deployment: tunnel, DNS, Access application + policies for the
# private hostname, the bypass for machine clients, the tunnel token handed to the server.
# docs/operations.md "Production with a private dashboard", docs/adr/0032.
#
# NOT YET RUN AGAINST CLOUDFLARE: written against the documented API v4 and tested against a mock
# (deploy/test/cloudflare_test.py). Run `plan` first; it only reads.
#
#   export CLOUDFLARE_API_TOKEN=…        # read from the environment only; never printed or written
#   deploy/cloudflare/setup.sh plan \
#     --zone example.com --domain argus.example.com --ingest-domain argus-in.example.com \
#     --origin-ip 203.0.113.10 --email you@example.com \
#     --tunnel-token-ssm /argus/argus-prod/tunnel-token --aws-profile … --aws-region eu-central-1
#   deploy/cloudflare/setup.sh apply …   # same options; idempotent
#   deploy/cloudflare/setup.sh teardown-plan … / teardown …
#   deploy/cloudflare/setup.sh routes    # the tunnel's machine-path rule and Access bypass paths
#
# Needs python3 (3.9+), and the aws CLI only with --tunnel-token-ssm.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
command -v python3 >/dev/null || { echo "python3 is required" >&2; exit 1; }
exec python3 -I "$HERE/cloudflare.py" "$@"
