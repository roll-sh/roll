# roll secrets' provider for the Secrets Store CSI Driver

A pod's volume gets a roll secrets environment's values as files, with no Kubernetes Secret
in etcd. Each pod logs in with its own service account token through a workload identity. A
login is reused for 5 minutes by mounts with the same token (rotation polls, a pod's other
volumes). The driver's tokens are bound to their pod, so every pod logs in once: a rollout of more
than 120 pods a minute behind one identity (roll's cap; 240 a minute per client address) waits on
429s while kubelet retries the mounts. A token roll refuses is dropped and the pod logs in again.
No call follows a redirect: a 307 or 308 fails the mount, and the pod's token goes nowhere else. A login's last answers are kept in memory for as long, for
that login alone, so a rotation poll after a change reads only the keys that changed
(`…/values/delta`); every mount still asks roll, and reads strictly. With `dynamic: "true"`, each
mount reads in full.
See docs/secrets.md, "Kubernetes".
Standard library only: the driver's gRPC is served over Go 1.24's unencrypted HTTP/2, with the
protocol's seven messages encoded in `wire.go`.

1. Install the [Secrets Store CSI Driver](https://secrets-store-csi-driver.sigs.k8s.io) with
   the API's URL in its `tokenRequests`:
   `helm install csi-secrets-store secrets-store-csi-driver/secrets-store-csi-driver -n kube-system --set "tokenRequests[0].audience=https://api.roll.example"`.
2. Install the provider with your API's URL:
   `helm install roll-csi ./chart -n kube-system --set apiUrl=https://api.roll.example`, or
   `kubectl apply -f deploy/provider.yaml` after setting its `-api`.
3. Let a service account log in:
   `roll secrets identities add web --issuer <the cluster's issuer> --audience https://api.roll.example --subject system:serviceaccount:default:web --for-env production`.
   Add `--jwks <(kubectl get --raw /openid/v1/jwks)` when roll can't reach the issuer.
4. Mount a SecretProviderClass with `provider: roll` (parameters in docs/secrets.md).

Where a pod's token goes is the provider's to say, not a SecretProviderClass's. The driver hands
every provider on the node the pods' tokens for all of its `tokenRequests` (AWS's
`sts.amazonaws.com`, Azure's `api://AzureADTokenExchange`, a Vault role's), and anyone who may
edit a class in a namespace could otherwise send those to a URL of their choosing:

- **The API** is the provider's `-api` (the chart's `apiUrl`, plus `apis`), set by whoever
  installs it, and required. A class leaves `api` out, or picks one of those; any other URL is
  refused.
- **The audience** is roll's: the provider's `-audience` (the chart's `audiences`), or the API's
  URL when unset. A class leaves `audience` out, or picks one of those; another provider's is
  refused, so only a token minted for roll is ever sent to roll.

Tests: `go test -race ./...` here (CI's `sdk-go` job), or without Go installed:
`docker run --rm -v "$PWD/..":/src -w /src/csi-provider golang:1.24-bookworm go test -race ./...`.
Built from `sdk/`: `docker build -f csi-provider/Dockerfile .`. Each `cli-v*` release pushes it as
`ghcr.io/roll-sh/roll-secrets-csi-provider`, for linux/amd64 and linux/arm64, tagged with its version
and `latest` (`.github/workflows/release-images.yml`); the chart defaults to its `appVersion`'s.
