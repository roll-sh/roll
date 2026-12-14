# The `roll` image (ghcr.io/roll-sh/roll; .github/workflows/release-images.yml): a release's own
# Linux binary, nothing compiled here. The build context is the directory image-context.sh makes
# (`<platform>/roll`, from the release's tarballs, checked against its SHA256SUMS and provenance):
#
#   deploy/cli/image-context.sh ctx cli-v0.3.0
#   docker buildx build -f deploy/cli/Dockerfile --platform linux/amd64,linux/arm64 ctx
#
# It's the injector's sidecar (sdk/kubernetes-operator/injector.go): its entrypoint is roll, `roll`
# is on PATH for the startup probe (`roll secrets agent --health`), and it runs with a read-only
# root filesystem as any user the pod names (the binary is root's, 0755; it writes only to the
# volumes mounted for it). distroless/cc for glibc (the release builds on ubuntu-22.04, glibc 2.35)
# and CA certificates; non-root (65532) by default.
# Bases are pinned by digest (the tag beside it), as release-images.yml builds this for a release:
# move a digest on purpose, with `docker buildx imagetools inspect <image>:<tag>`.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
ARG TARGETPLATFORM
COPY --chmod=0755 ${TARGETPLATFORM}/roll /usr/local/bin/roll
ENTRYPOINT ["/usr/local/bin/roll"]
