#!/usr/bin/env bash
# Assembles the release bundles install.sh runs from. One release = one version string that the
# installer, compose.yaml and release.env carry, and one image (per architecture) pinned by its
# layer digest, its git revision and, when it was pushed, its registry digest.
#
#   VERSION=0.2.0 GIT_SHA=<sha> [DIGEST=sha256:<index digest>] \
#   IMAGE_AMD64=argus-image-amd64.tar.gz IMAGE_ARM64=argus-image-arm64.tar.gz \
#   OUT=dist deploy/release/make-bundle.sh
#
# Writes OUT/argus-VERSION-linux-ARCH.tar.gz for every image given (installs without a registry:
# the image is inside) and OUT/argus-VERSION.tar.gz without images (pulls REPO@DIGEST; needs DIGEST).
# The image archives are what the image workflow exports (`docker save`).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
DEPLOY="$(dirname "$HERE")"
: "${VERSION:?set VERSION}" "${GIT_SHA:?set GIT_SHA}"
REPO="${REPO:-ghcr.io/saati-ne-kadar/argus}"
DIGEST="${DIGEST:-}"
OUT="${OUT:-dist}"
case "$VERSION" in *[!0-9A-Za-z.+-]*) echo "VERSION may contain letters, digits, . + - only"; exit 1 ;; esac
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
STAGE="$WORK/argus-$VERSION"
mkdir -p "$STAGE"

{
  echo "# Argus release $VERSION. install.sh reads this file; do not edit."
  echo "ARGUS_VERSION=$VERSION"
  echo "ARGUS_IMAGE_REPO=$REPO"
  echo "ARGUS_IMAGE_DIGEST=$DIGEST"
  echo "ARGUS_GIT_SHA=$GIT_SHA"
} >"$STAGE/release.env"
for arch in amd64 arm64; do
  var="IMAGE_$(echo "$arch" | tr '[:lower:]' '[:upper:]')"
  img="${!var:-}"
  [ -n "$img" ] || continue
  [ -f "$img" ] || { echo "$var: $img not found"; exit 1; }
  rev="$(python3 -I "$HERE/image-layers.py" --revision "$img")"
  [ "$rev" = "$GIT_SHA" ] || { echo "$img was built from '$rev', not $GIT_SHA"; exit 1; }
  echo "ARGUS_IMAGE_LAYERS_$(echo "$arch" | tr '[:lower:]' '[:upper:]')=$(python3 -I "$HERE/image-layers.py" "$img")" >>"$STAGE/release.env"
done

sed "1s/^# argus-release: .*/# argus-release: $VERSION/" "$DEPLOY/compose.yaml" >"$STAGE/compose.yaml"
head -1 "$STAGE/compose.yaml" | grep -qx "# argus-release: $VERSION" || { echo "compose.yaml has no release stamp line"; exit 1; }
cp "$DEPLOY/Caddyfile" "$DEPLOY/Caddyfile.split" "$DEPLOY/routes.tsv" "$STAGE/"
# The Cloudflare side of the split deployment runs on the operator's machine (docs/operations.md).
mkdir -p "$STAGE/cloudflare"
install -m 755 "$DEPLOY/cloudflare/setup.sh" "$STAGE/cloudflare/"
cp "$DEPLOY/cloudflare/cloudflare.py" "$STAGE/cloudflare/"
cp "$DEPLOY/.env.example" "$STAGE/env.example"
install -m 755 "$DEPLOY/install.sh" "$DEPLOY/backup.sh" "$DEPLOY/restore-drill.sh" "$STAGE/"
cp "$DEPLOY/../docs/operations.md" "$STAGE/OPERATIONS.md" 2>/dev/null || true

SUM="$(command -v sha256sum || true)"; [ -n "$SUM" ] || SUM="shasum -a 256"
# shellcheck disable=SC2086 # $SUM is a command with arguments
sums() { (cd "$1" && find . -type f ! -name SHA256SUMS | sed 's#^\./##' | sort | xargs $SUM >SHA256SUMS); }

if [ -n "$DIGEST" ]; then
  sums "$STAGE"
  tar -C "$WORK" -czf "$OUT/argus-$VERSION.tar.gz" "argus-$VERSION"
  echo "$OUT/argus-$VERSION.tar.gz (pulls $REPO@$DIGEST)"
fi
for arch in amd64 arm64; do
  var="IMAGE_$(echo "$arch" | tr '[:lower:]' '[:upper:]')"
  img="${!var:-}"
  [ -n "$img" ] || continue
  rm -rf "$STAGE/images" && mkdir -p "$STAGE/images"
  cp "$img" "$STAGE/images/argus-$arch.tar.gz"
  sums "$STAGE"
  tar -C "$WORK" -czf "$OUT/argus-$VERSION-linux-$arch.tar.gz" "argus-$VERSION"
  echo "$OUT/argus-$VERSION-linux-$arch.tar.gz ($(du -h "$OUT/argus-$VERSION-linux-$arch.tar.gz" | cut -f1), image inside)"
done
rm -rf "$STAGE/images"
