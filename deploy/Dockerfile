# syntax=docker/dockerfile:1
# One image, two commands: `argus server` and `argus worker` (RFC §4).
# Base images are pinned by the digest of their multi-arch index (amd64 + arm64), read from Docker
# Hub on 2026-11-14, so one commit builds from one set of bases; Dependabot proposes new digests
# (.github/dependabot.yml). Bump a tag and its digest together.

FROM node:24-bookworm-slim@sha256:dc26ae92c9fb15cf6b1d63e20f0944b2efe0f115b20e00be48fb23fceb061c54 AS dashboard
WORKDIR /src
RUN corepack enable
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml tsconfig.base.json ./
COPY packages packages
COPY apps/dashboard apps/dashboard
RUN pnpm install --frozen-lockfile --filter @argus/dashboard... \
 && pnpm --filter @argus/dashboard build

FROM rust:1.100.1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS build
WORKDIR /src
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY crates crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p argus-cli \
 && cp target/release/argus /usr/local/bin/argus

FROM debian:bookworm-slim@sha256:734a72b3d6142a71993b4bc580ca01d8ca687f77a2c422d96a961d3376b179bc
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tini \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home /var/lib/argus --create-home argus \
 # The data dir must exist and belong to the service user BEFORE it becomes a volume: a named
 # volume takes its ownership from the image, and a root-owned one makes the server exit.
 && install -d -o argus -g argus -m 0750 /var/lib/argus/data
COPY --from=build /usr/local/bin/argus /usr/local/bin/argus
COPY --from=dashboard /src/apps/dashboard/dist /usr/share/argus/dashboard
COPY THIRD_PARTY.md /usr/share/doc/argus/THIRD_PARTY.md
ENV ARGUS_DATA_DIR=/var/lib/argus/data \
    ARGUS_DASHBOARD_DIR=/usr/share/argus/dashboard \
    ARGUS_BIND=0.0.0.0:8787 \
    ARGUS_LOG_FORMAT=json
USER argus
VOLUME /var/lib/argus/data
EXPOSE 8787
ENTRYPOINT ["/usr/bin/tini", "--", "argus"]
CMD ["server"]
