# Build from sdk/ (the provider uses the Go client beside it): docker build -f csi-provider/Dockerfile .
# Built on the builder's own platform and cross-compiled for the target's (no emulation for arm64).
# Bases are pinned by digest (the tag beside it), as release-images.yml builds this for a release:
# move a digest on purpose, with `docker buildx imagetools inspect <image>:<tag>`.
FROM --platform=$BUILDPLATFORM golang:1.24-bookworm@sha256:1a6d4452c65dea36aac2e2d606b01b4a029ec90cc1ae53890540ce6173ea77ac AS build
ARG TARGETOS TARGETARCH
WORKDIR /src
COPY go/secrets go/secrets
COPY csi-provider csi-provider
RUN cd csi-provider && CGO_ENABLED=0 GOOS=$TARGETOS GOARCH=$TARGETARCH go build -trimpath -ldflags=-s -o /roll-csi-provider .

FROM gcr.io/distroless/static:nonroot@sha256:8ce6dd87e9823c5b48dcfb2c8604714ccb351ce59607327bcc4957448da279b5
COPY --from=build /roll-csi-provider /roll-csi-provider
ENTRYPOINT ["/roll-csi-provider"]
