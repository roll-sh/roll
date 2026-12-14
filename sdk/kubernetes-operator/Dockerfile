# Build from sdk/ (the operator uses the Go client beside it): docker build -f kubernetes-operator/Dockerfile .
# Built on the builder's own platform and cross-compiled for the target's (no emulation for arm64).
FROM --platform=$BUILDPLATFORM golang:1.24-bookworm AS build
ARG TARGETOS TARGETARCH
WORKDIR /src
COPY go/secrets go/secrets
COPY kubernetes-operator kubernetes-operator
RUN cd kubernetes-operator && CGO_ENABLED=0 GOOS=$TARGETOS GOARCH=$TARGETARCH go build -trimpath -ldflags=-s -o /operator .

FROM gcr.io/distroless/static:nonroot
COPY --from=build /operator /operator
ENTRYPOINT ["/operator"]
