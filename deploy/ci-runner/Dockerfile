# What roll's own CI machines boot (virtual machines, each its own kernel), two images:
#
#   checks    roll's own checks (docs/code/ci-hosted.md): `roll ci runner up` and Docker, which runs
#             each check in a container of its own image. Small: a check brings its tools.
#   actions   one GitHub Actions job that says `runs-on: roll` (docs/code/ci-actions.md): GitHub's
#             own runner, Docker, and the tools workflows expect to find.
#
# roll's machines start `dockerd` themselves when the image has it, with its data on the home disk,
# and mount that disk on the home (/home/roll, /home/runner): nothing the image needs lives there.
# Everything else a machine writes is an overlay of 2 GB (entry.sh moves the big places over).
#
# .github/workflows/ci-image.yml builds both and publishes their digests to the servers. By hand,
# from the repository root, with a Linux `roll` in deploy/ci-runner/.prebuilt/roll:
#   docker build -f deploy/ci-runner/Dockerfile --target checks -t roll-ci-checks .
#   docker build -f deploy/ci-runner/Dockerfile --target actions -t roll-ci-actions .

# Docker's own static builds, and its buildx and compose plugins.
FROM docker:29-dind AS docker

FROM ubuntu:24.04 AS base
ENV DEBIAN_FRONTEND=noninteractive LANG=C.UTF-8
# Without Ubuntu's own user `ubuntu`: it has the id 1000, which is ours here.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates iptables git xz-utils pigz \
 && rm -rf /var/lib/apt/lists/* \
 && userdel ubuntu && rm -rf /home/ubuntu \
 && groupadd --system docker
# No containerd of its own: dockerd has it built in, and this image left the file out.
COPY --from=docker /usr/local/bin/containerd-shim-runc-v2 /usr/local/bin/ctr \
     /usr/local/bin/docker /usr/local/bin/docker-init /usr/local/bin/docker-proxy /usr/local/bin/dockerd \
     /usr/local/bin/runc /usr/local/bin/
COPY --from=docker /usr/local/libexec/docker/cli-plugins /usr/local/libexec/docker/cli-plugins

FROM base AS checks
RUN useradd --create-home --uid 1000 --groups docker --shell /bin/bash roll
COPY deploy/ci-runner/.prebuilt/roll /usr/local/bin/roll
WORKDIR /home/roll
ENV HOME=/home/roll
CMD ["roll", "ci", "runner", "up"]

FROM base AS runner
# GitHub gives no jobs to a runner more than 30 days behind its newest: the workflow asks for the
# newest each week and passes its version and the digest GitHub lists for it.
ARG RUNNER_VERSION=2.339.1
ARG RUNNER_SHA256=54f810059f43463d2caf9d57fec2fc04fab8f57fd207c6d77be57ff7f07ba11f
COPY deploy/ci-runner/patch-runner.sh /patch-runner.sh
RUN apt-get update && apt-get install -y --no-install-recommends curl \
 && curl -fsSL --proto '=https' --retry 5 -o /runner.tar.gz \
      "https://github.com/actions/runner/releases/download/v${RUNNER_VERSION}/actions-runner-linux-x64-${RUNNER_VERSION}.tar.gz" \
 && echo "$RUNNER_SHA256  /runner.tar.gz" | sha256sum -c - \
 && mkdir -p /opt/actions-runner \
 && tar -xzf /runner.tar.gz -C /opt/actions-runner \
 && /patch-runner.sh /opt/actions-runner/bin/Runner.Worker.dll

FROM base AS actions
# What GitHub's own ubuntu-24.04 has that workflows use without setting it up. Languages come from
# their setup-… actions, as there, except the ones scripts just call: Node, Python, C and C++.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      acl autoconf automake bison brotli build-essential bzip2 clang cmake curl dnsutils file flex ftp gettext gh git-lfs \
      gnupg iproute2 iputils-ping jq libcurl4-openssl-dev libffi-dev libicu-dev libsqlite3-dev libssl-dev libtool libxml2-dev \
      libyaml-dev lld locales lsb-release make mold net-tools netcat-openbsd ninja-build openssh-client p7zip-full parallel \
      patchelf pkg-config pipx postgresql-client protobuf-compiler python3 python3-dev python3-pip python3-venv rsync rustup \
      shellcheck software-properties-common sqlite3 sshpass sudo swig tar telnet time tree tzdata unzip wget xvfb zip zlib1g-dev zstd zsync \
 && rm -rf /var/lib/apt/lists/* \
 && ln -s /usr/bin/python3 /usr/local/bin/python \
 && sed -i 's/^# *en_US.UTF-8/en_US.UTF-8/' /etc/locale.gen && locale-gen \
 && git lfs install --system \
 && git config --system --add safe.directory '*' \
 && useradd --create-home --uid 1000 --groups docker,adm --shell /bin/bash runner \
 && echo 'runner ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/runner && chmod 0440 /etc/sudoers.d/runner \
 && mkdir -p /opt/hostedtoolcache && chown runner:runner /opt/hostedtoolcache
COPY --from=node:24-bookworm-slim /usr/local/bin/node /usr/local/bin/node
COPY --from=node:24-bookworm-slim /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
 && ln -s ../lib/node_modules/corepack/dist/corepack.js /usr/local/bin/corepack \
 && node --version && npm --version
COPY --from=runner --chown=runner:runner /opt/actions-runner /opt/actions-runner
COPY deploy/ci-runner/entry.sh deploy/ci-runner/job-started.sh /usr/local/lib/roll/
# Last: it changes most.
COPY deploy/ci-runner/.prebuilt/roll /usr/local/bin/roll
WORKDIR /home/runner
ENV HOME=/home/runner \
    LANG=C.UTF-8 \
    RUNNER_TOOL_CACHE=/opt/hostedtoolcache \
    AGENT_TOOLSDIRECTORY=/opt/hostedtoolcache \
    ACTIONS_RUNNER_HOOK_JOB_STARTED=/usr/local/lib/roll/job-started.sh \
    ImageOS=ubuntu24
CMD ["/usr/local/lib/roll/entry.sh"]
