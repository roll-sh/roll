# The roll code agents sandbox: a machine roll hosts for an owner (docs/code/agents.md,
# "Sandboxes"). It runs `roll agent up` with the machine token roll gives it in its environment
# (ROLL_API_URL, ROLL_AGENT_TOKEN, ROLL_AGENT_MACHINE, …), as two users (docs/code/agents.md,
# "Two users"): on a fresh home the daemon is `roll`, and providers, terminals, git and everything
# they start are `agent` (home /home/roll/agent), which can't read the daemon's data. The
# container starts as root only for the daemon to drop to `roll` at once, keeping CAP_SETUID,
# CAP_SETGID and CAP_KILL (the docker backend adds exactly those back). The container's env never
# reaches a dynamically linked program as root: the static entrypoint (entry.c) hands it over in a
# memfd that goes only to what agents run, and starts tini and roll with a fixed env. An older image's home, or a container
# without those capabilities, runs as `roll` alone with none, as before, and a bot's turn there
# never gets full access; root that can't drop doesn't start. It carries
# git, node, ripgrep and the Codex and Claude Code CLIs at pinned versions. Providers are logged in
# by the owner, in a terminal on the canvas (`claude /login`, `codex login --device-auth`: as
# `agent`, so the logins are in its home), or
# get API keys through the sandbox's env. It also carries a pinned CLIProxyAPI release, so the
# sandbox can host an org's pool (docs/code/bots.md §6.3).
#
# Build from the repository root:
#   docker build -f deploy/agent/Dockerfile -t roll-agent-sandbox .
# On roll's machines, .github/workflows/agent-image.yml builds it on every change to what it's made
# of (deploy/agent/inputs.sh) and publishes its digest to the servers (docs/code/agents.md,
# "The image"). It serves no HTTP. The machine's disk is mounted on /home/roll (the image user's
# home), so nothing the image needs lives there.
# Where `roll` comes from: `build` builds it here; `roll-prebuilt` takes the one the workflow built
# outside Docker with the deploy's compiler cache (deploy/agent/.prebuilt/roll).
ARG ROLL_STAGE=build

FROM rust:1-trixie AS build
# `dev` builds faster for tests; images you deploy use `release`.
ARG PROFILE=release
ARG CARGO_BUILD_JOBS=8
WORKDIR /src
COPY . .
RUN --mount=type=cache,id=roll-agent-target,sharing=locked,target=/src/target \
    --mount=type=cache,id=roll-cargo-registry,sharing=locked,target=/usr/local/cargo/registry \
    CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS} \
    cargo build --profile "$PROFILE" -p roll-cli --bin roll \
 && dir=$([ "$PROFILE" = dev ] && echo debug || echo "$PROFILE") \
 && cp "target/$dir/roll" /usr/local/bin/roll \
 && strip --strip-unneeded /usr/local/bin/roll

# CLIProxyAPI (MIT, github.com/router-for-me/CLIProxyAPI) for an org's pool: the project's own
# release build without plugins, pinned. The archive is checked against the digest GitHub lists for
# the release asset, and the binary against its own, here at build time; the daemon checks the
# binary again before every start (`sha256` in /etc/roll/pool.toml). roll never downloads or
# builds it at runtime. A new release is new hashes here and a new image.
FROM rust:1-trixie AS cliproxyapi
ARG TARGETARCH
ARG CLIPROXYAPI_VERSION=8.1.4
ARG CLIPROXYAPI_AMD64_TARBALL=6c03da0e408f63ed7190f4b9f6bd1011b034e9d7601ea07adc1701c5f4e1b2f9
ARG CLIPROXYAPI_AMD64_BINARY=7d34b243a2224d5d5c61fb7f51f79ba34ed687dec2891487d9906d7e2ee2298b
ARG CLIPROXYAPI_ARM64_TARBALL=6c7c471d0a898774b31f94e08f9f2ffe90f8287d31b6b42c4a95e0246bf82e4a
ARG CLIPROXYAPI_ARM64_BINARY=1aec1aedd2ea05301ec1c19acb24ecbe630a21191f56c0d03a8a58618f249c36
RUN set -eu; \
    arch="${TARGETARCH:-$(dpkg --print-architecture)}"; \
    case "$arch" in \
      amd64) asset=amd64; tarball="$CLIPROXYAPI_AMD64_TARBALL"; binary="$CLIPROXYAPI_AMD64_BINARY" ;; \
      arm64) asset=aarch64; tarball="$CLIPROXYAPI_ARM64_TARBALL"; binary="$CLIPROXYAPI_ARM64_BINARY" ;; \
      *) echo "no pinned CLIProxyAPI for $arch" >&2; exit 1 ;; \
    esac; \
    mkdir -p /out/usr/local/lib/cliproxyapi /out/usr/share/doc/cliproxyapi /out/etc/roll /tmp/cpa; \
    curl -fsSL --proto '=https' -o /tmp/cpa.tar.gz \
      "https://github.com/router-for-me/CLIProxyAPI/releases/download/v${CLIPROXYAPI_VERSION}/CLIProxyAPI_${CLIPROXYAPI_VERSION}_linux_${asset}_no-plugin.tar.gz"; \
    echo "$tarball  /tmp/cpa.tar.gz" | sha256sum -c -; \
    tar -xzf /tmp/cpa.tar.gz -C /tmp/cpa cli-proxy-api LICENSE; \
    echo "$binary  /tmp/cpa/cli-proxy-api" | sha256sum -c -; \
    install -m 0755 /tmp/cpa/cli-proxy-api /out/usr/local/lib/cliproxyapi/cli-proxy-api; \
    install -m 0644 /tmp/cpa/LICENSE /out/usr/share/doc/cliproxyapi/LICENSE; \
    printf '# The pinned CLIProxyAPI this image carries to host a pool (deploy/agent/Dockerfile).\n# `roll agent up` reads it through ROLL_AGENT_POOL when config.toml has no [pool].\n# No url and no listen: only this sandbox reaches it (docs/code/bots.md §6.3).\n[pool]\nproxy = "/usr/local/lib/cliproxyapi/cli-proxy-api"\nsha256 = "%s"\nversion = "v%s"\n' \
      "$binary" "$CLIPROXYAPI_VERSION" > /out/etc/roll/pool.toml

# The entrypoint (deploy/agent/entry.c): static, against musl, so no loader reads the container's
# env while it runs as root. It hands that env over in a memfd and starts tini with a fixed one.
FROM debian:trixie-slim AS entry
RUN apt-get update && apt-get install -y --no-install-recommends musl-tools binutils && rm -rf /var/lib/apt/lists/*
COPY deploy/agent/entry.c /src/entry.c
RUN mkdir -p /out && musl-gcc -static -Os -Wall -Wextra -Werror -o /out/roll-entry /src/entry.c && strip /out/roll-entry \
 && ! readelf -l /out/roll-entry | grep -q INTERP

FROM scratch AS roll-prebuilt
COPY deploy/agent/.prebuilt/roll /usr/local/bin/roll

FROM ${ROLL_STAGE} AS roll-bin

FROM node:24-trixie-slim
# The provider CLIs, pinned: a new version is a new image (and a new ROLL_MACHINES_IMAGE digest).
ARG CODEX_VERSION=0.164.0
ARG CLAUDE_CODE_VERSION=2.1.310
# tini reaps what agents leave behind and forwards SIGTERM so `roll agent up` stops cleanly.
# The rest is what coding agents reach for from their shell. `agent` can't install packages
# (it's never root), so what a project needs to compile is here: C and C++, the headers most
# native modules link, cmake, Python's venv and headers, and rustup, whose first `cargo` gets the
# project's own Rust. mold is the linker: GNU ld takes over twice its memory and is what a big
# build fills a sandbox with (`-fuse-ld=bfd` still picks GNU's). bubblewrap and socat seal a bot's
# commands (docs/code/bots.md, "Sealed commands"). libnss-myhostname answers `localhost`, every
# `*.localhost` and the machine's own name without a name server, on machines without /etc/hosts
# too (the daemon writes one where it starts as root: agent_host::user).
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates tini git openssh-client ripgrep curl less procps jq unzip xz-utils make python3 locales \
      build-essential mold pkg-config cmake libssl-dev zlib1g-dev protobuf-compiler \
      python3-dev python3-venv python3-pip rustup \
      gh sqlite3 postgresql-client rsync zip wget file bubblewrap socat libnss-myhostname \
 && ln -s /usr/bin/mold /usr/local/bin/ld \
 && sed -i 's/^hosts:.*/hosts:          files myhostname dns/' /etc/nsswitch.conf \
 && mkdir -p /etc/rustup \
 && printf 'version = "12"\ndefault_toolchain = "stable"\nprofile = "minimal"\n' > /etc/rustup/settings.toml \
 && sed -i 's/^# *en_US.UTF-8/en_US.UTF-8/' /etc/locale.gen && locale-gen \
 && rm -rf /var/lib/apt/lists/* \
 && npm install -g --omit=dev "@openai/codex@${CODEX_VERSION}" "@anthropic-ai/claude-code@${CLAUDE_CODE_VERSION}" \
 && npm cache clean --force \
 && git config --system init.defaultBranch main \
 && useradd --create-home --uid 10001 --shell /bin/bash roll \
 && useradd --no-create-home --home-dir /home/roll/agent --uid 10002 --user-group --shell /bin/bash agent \
 && usermod -aG agent roll
# machined fetches layers one at a time. Keep the pinned proxy and its metadata
# together, and the frequently changing daemon last.
COPY --from=cliproxyapi /out/ /
COPY --from=entry /out/roll-entry /usr/local/lib/roll/entry
COPY --from=roll-bin /usr/local/bin/roll /usr/local/bin/roll
# No USER: root, which `roll agent up` leaves for `roll` before anything else
# (ROLL_AGENT_RUN_AS; agent_host::user). On a fresh home the daemon makes /home/roll/agent (roll's,
# group agent, 2770); an older image's home is left as it is.
WORKDIR /home/roll
# IS_SANDBOX: Claude Code allows full access in a sandbox it's told about (it refuses as root
# otherwise; it runs as `agent` anyway). The CLIs are pinned in the image: they don't update
# themselves into the home volume. ROLL_AGENT_POOL: the pool's proxy, as above. ROLL_AGENT_RUN_AS:
# agents run as `agent`; a daemon that can't switch to it runs as one user and says so.
ENV IS_SANDBOX=1 \
    SHELL=/bin/bash \
    LANG=en_US.UTF-8 \
    TERM=xterm-256color \
    DISABLE_AUTOUPDATER=1 \
    ROLL_AGENT_POOL=/etc/roll/pool.toml \
    ROLL_AGENT_RUN_AS=agent
# Read by the docker backend, and published with the image for roll's machines (agent-image.yml):
# new sandboxes of this image get ROLL_AGENT_LAYOUT (two users).
LABEL sh.roll.agent.layout=two-users
# The static entrypoint first: tini and roll are dynamic, and start only with its fixed env.
ENTRYPOINT ["/usr/local/lib/roll/entry", "/usr/bin/tini", "-s", "--"]
CMD ["roll", "agent", "up"]
