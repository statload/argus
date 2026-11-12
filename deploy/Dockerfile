# syntax=docker/dockerfile:1
# One image, two commands: `argus server` and `argus worker` (RFC §4).

FROM node:24-bookworm-slim AS dashboard
WORKDIR /src
RUN corepack enable
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml tsconfig.base.json ./
COPY packages packages
COPY apps/dashboard apps/dashboard
RUN pnpm install --frozen-lockfile --filter @argus/dashboard... \
 && pnpm --filter @argus/dashboard build

FROM rust:1.99.1-bookworm AS build
WORKDIR /src
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY crates crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p argus-cli \
 && cp target/release/argus /usr/local/bin/argus

FROM debian:bookworm-slim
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
