# The roll cloud fleet image: `rolld` with every product, and the dashboard's production server.
# Every fleet node runs it twice, as the two containers of one ECS task (deploy/cloud/README.md):
#
#   rolld       the default command
#   dashboard   `dashboard`: the dashboard on 127.0.0.1:3000, which rolld proxies to
#
# The `fetch` target is roll's small image beside customer code in isolated Fargate tasks
# (`roll-fetch`; docs/cloud/README.md, "Isolated work"), pushed as `fetch-<tag>`:
#   docker buildx build --platform linux/arm64 -f deploy/cloud/Dockerfile --target fetch -t roll-fetch .
#
# Build from the repository root (it uses deploy/cloud/Dockerfile.dockerignore):
#   docker build -f deploy/cloud/Dockerfile -t roll-cloud .
# For the fleet (Graviton), on an arm64 host or with buildx:
#   docker buildx build --platform linux/arm64 -f deploy/cloud/Dockerfile -t roll-cloud .
#
# No syntax directive: BuildKit has a Dockerfile frontend of its own, which knows all that's used here,
# and is pinned by digest with it (deploy.yml). The directive would take one from Docker Hub instead, by
# a tag and on every build, and when that refuses (below) there's no build.
#
# Layers are ordered for the cache: Rust dependencies (cargo-chef) and node_modules are only
# rebuilt when Cargo.lock or pnpm-lock.yaml changes.
# Docker Hub's official images through AWS's mirror (ECR Public), pinned: Docker Hub refuses the
# shared GitHub runners' addresses at times ("429 Too Many Requests: too many failed login
# attempts for username or IP address", 2026-12-16), and no deploy may depend on it. Nor on AWS's
# alone, which has refused too: deploy.sh takes the same digests from the other one then (bases.sh).
ARG RUST_IMAGE=public.ecr.aws/docker/library/rust:1-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2
ARG NODE_IMAGE=public.ecr.aws/docker/library/node:24-trixie-slim@sha256:dba4ec110a0d6a2f5c030319586a231e634325e344b80577e25f9cbf303aa6f7
ARG DEBIAN_IMAGE=public.ecr.aws/docker/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
# The dashboard assets of the last builds (`dashboard-assets`, the previous build's image of that
# target; deploy.sh push passes it). Unset: this build's only.
ARG DASHBOARD_ASSETS=dashboard-assets-none
# Where rolld and roll-fetch come from: `rolld` builds them here; `rolld-prebuilt` takes the ones
# `deploy.sh build` made outside Docker, with its compiler cache (deploy/cloud/.prebuilt/).
ARG ROLLD_STAGE=rolld
# A previous fleet image contains only rolld. Its companion contains roll-fetch.
ARG FETCH_STAGE=rolld-bin

# ── rolld ──
FROM ${RUST_IMAGE} AS chef
# rolld links roll tasks, whose SQLite session support runs bindgen (libclang) at build time.
RUN apt-get update && apt-get install -y --no-install-recommends libclang-dev && rm -rf /var/lib/apt/lists/*
RUN cargo install cargo-chef --locked --version 0.1.78
WORKDIR /src

FROM chef AS plan
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY vendor vendor
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS rolld
# `dev` builds faster for a local smoke test; images the fleet runs use `fleet` (release with
# more codegen units, so the build fits the CI runner's memory: Cargo.toml).
ARG PROFILE=fleet
# Unset: every core. CI and shared machines pass a number.
ARG CARGO_BUILD_JOBS
ENV CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_INCREMENTAL=0
COPY --from=plan /src/recipe.json recipe.json
# The vendored crates are [patch]ed in by path, which the recipe doesn't carry.
COPY vendor vendor
RUN cargo chef cook --profile "$PROFILE" --recipe-path recipe.json -p rolld
COPY Cargo.toml Cargo.lock ./
COPY crates crates
# The build's peak memory goes in the log: the runner has 16 GB (and swap, deploy.yml).
RUN cargo build --profile "$PROFILE" -p rolld --bin rolld -p roll-fetch --bin roll-fetch \
 && { echo "peak memory: $(( $(cat /sys/fs/cgroup/memory.peak 2>/dev/null || echo 0) / 1048576 )) MiB"; } \
 && dir=$([ "$PROFILE" = dev ] && echo debug || echo "$PROFILE") \
 && cp "target/$dir/rolld" "target/$dir/roll-fetch" /usr/local/bin/ \
 && strip --strip-debug /usr/local/bin/rolld /usr/local/bin/roll-fetch

FROM scratch AS rolld-prebuilt
COPY deploy/cloud/.prebuilt/rolld deploy/cloud/.prebuilt/roll-fetch /usr/local/bin/

FROM ${ROLLD_STAGE} AS rolld-bin
FROM ${FETCH_STAGE} AS fetch-bin

# ── roll-fetch: its own small image (no shell needed, root only to write the task's volumes) ──
FROM ${DEBIAN_IMAGE} AS fetch
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --link --from=fetch-bin /usr/local/bin/roll-fetch /usr/local/bin/roll-fetch
CMD ["roll-fetch"]

# ── the dashboard ──
# Vite runs natively on the builder. Package production dependencies for
# the target, since they include native libraries such as resvg. BuildKit
# shares the install on native arm64 builds.
FROM scratch AS dashboard-inputs
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml /
COPY packages /packages
COPY apps/dashboard/package.json /apps/dashboard/package.json

FROM ${NODE_IMAGE} AS dashboard-runtime
WORKDIR /src
COPY --from=dashboard-inputs / ./
ENV pnpm_config_enable_global_virtual_store=false
RUN npm install -g "$(node -p 'require("./package.json").packageManager')" && pnpm install --frozen-lockfile --filter dashboard...
RUN pnpm --filter dashboard deploy --prod --legacy /out

FROM --platform=$BUILDPLATFORM ${NODE_IMAGE} AS dashboard
WORKDIR /src
COPY --from=dashboard-inputs / ./
ENV pnpm_config_enable_global_virtual_store=false
RUN npm install -g "$(node -p 'require("./package.json").packageManager')" && pnpm install --frozen-lockfile --filter dashboard...
COPY apps/dashboard apps/dashboard
COPY docs/apps/openapi.json docs/apps/openapi.json
# The API as browsers reach it, built into the client. The server reaches rolld at ROLL_API_URL.
ARG VITE_ROLL_API=https://api.roll.sh
# History already carries every asset of this build. Ship each chunk once.
RUN pnpm --filter dashboard build && mv apps/dashboard/dist/client/assets /assets

# ── the dashboard's assets: this build's and the last builds' ──
# A tab keeps loading chunks of the build it started on, after a deploy too (apps/dashboard/assets.mjs).
FROM ${NODE_IMAGE} AS dashboard-assets-none
RUN mkdir -p /history/assets /history/builds

FROM ${DASHBOARD_ASSETS} AS dashboard-assets-before

FROM dashboard AS dashboard-assets-merge
COPY --from=dashboard-assets-before /history /history
ARG ROLL_COMMIT=""
RUN node apps/dashboard/assets.mjs keep /assets /history "${ROLL_COMMIT:-local}"

# Pushed as the next build's DASHBOARD_ASSETS (deploy.sh push).
FROM scratch AS dashboard-assets
COPY --from=dashboard-assets-merge /history /history

# ── the image ──
FROM ${NODE_IMAGE}
# Amazon RDS's CA bundle, so an outside Postgres on RDS works with sslmode=verify-full.
ADD https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem /etc/roll/rds-global-bundle.pem
# tini forwards SIGTERM so a stopping node drains; curl reads instance metadata at start; git
# builds the shared clone packs (docs/code/architecture.md).
RUN chmod 755 /etc/roll && chmod 644 /etc/roll/rds-global-bundle.pem \
 && apt-get update && apt-get install -y --no-install-recommends ca-certificates git tini curl && rm -rf /var/lib/apt/lists/* \
 && useradd --system --home /data --create-home --uid 10001 roll
COPY --link --from=rolld-bin /usr/local/bin/rolld /usr/local/bin/rolld
COPY --link --from=dashboard-runtime /out /opt/roll/dashboard
COPY --link --from=dashboard /src/apps/dashboard/server.mjs /src/apps/dashboard/assets.mjs /opt/roll/dashboard/
COPY --link --from=dashboard /src/apps/dashboard/dist /opt/roll/dashboard/dist
COPY --link --from=dashboard-assets /history/assets /opt/roll/dashboard/dist/client/assets
COPY --link --from=dashboard-assets /history/builds /opt/roll/dashboard/builds
COPY --chmod=755 deploy/cloud/entrypoint.sh /usr/local/bin/roll-cloud-entrypoint
COPY --chmod=755 deploy/cloud/health.sh /usr/local/bin/roll-health
USER roll
WORKDIR /data
# What's deployed, for `GET /v1/info` and the footer (deploy.sh push sets them). After every
# RUN: a build argument changes the cache key of the RUN steps that follow it.
ARG ROLL_COMMIT=""
ARG ROLL_COMMITTED_AT=""
# The rest of the node's settings come from the task definition (docs/cloud/README.md, "Node
# settings") and, for ROLL_NODE_ID, ROLL_ZONE and ROLL_ADVERTISE_URL, from instance metadata.
# ROLL_SWAP_RESTART_AFTER is here, not left to its default, because a swap doesn't replace the
# supervisor: a change to this environment does (README.md, "Swaps").
ENV ROLL_HOME=/data \
    ROLL_COMMIT=${ROLL_COMMIT} \
    ROLL_COMMITTED_AT=${ROLL_COMMITTED_AT} \
    ROLL_API=0.0.0.0:7070 \
    ROLL_CODE_DB_CA=/etc/roll/rds-global-bundle.pem \
    ROLL_SWAP_RESTART_AFTER=600 \
    NODE_ENV=production
EXPOSE 8443 5432 6379 9092 9042 5671 8883 61614 5551 7070
# Local state is a cache; everything durable is in S3, DynamoDB and the system database.
VOLUME /data
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/roll-cloud-entrypoint"]
CMD ["rolld"]
