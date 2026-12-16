# The roll secrets Kubernetes operator

Keeps a Secret in step with a roll secrets environment, the way Infisical's and Doppler's
operators do. It pulls: it logs in with its own service account token through a workload
identity, so roll holds no credential for the cluster (the `kubernetes` sync pushes, with one).

```yaml
apiVersion: roll.sh/v1
kind: RollSecret
metadata:
  name: web          # the Secret's name too, unless spec.secretName says otherwise
  namespace: apps
spec:
  environment: production
  path: /api         # optional
```

- It long-polls each RollSecret's digest, so a change reaches its Secret within seconds, and checks
  every `ROLL_SYNC_EVERY` anyway (default 30s). It reads values only when the digest moved, or the
  Secret is missing. Past 32 held polls per login, roll answers at once, and those RollSecrets fall
  back to the interval.
- It keeps each RollSecret's last answer in memory, so a read after a change asks only for the keys
  that changed (`…/values/delta`); roll answers the whole folder whenever it can't prove the delta
  exact. A restarted operator reads each folder in full once.
- It writes only Secrets it made: labelled `roll.sh/managed-by: rollsecret` and owned by their
  RollSecret, so deleting the RollSecret deletes them. A Secret of the same name someone else made
  is left alone, and the RollSecret's status says so. An update sets only what's the operator's
  (the data, its label, its owner reference): labels, annotations, other owners and finalizers
  other tools put on the Secret (Reloader, Argo CD) stay.
- Its ClusterRole (or each namespace's Role) has `update` on `rollsecrets/finalizers`: a Secret names its RollSecret as owner
  with `blockOwnerDeletion`, which OpenShift (and any cluster with the
  `OwnerReferencesPermissionEnforcement` admission plugin) allows only to whoever may set the
  owner's finalizers. Without it no Secret is made there, and every status says 403. A role of
  your own needs the same rule.
- Values that don't resolve leave the Secret as it was, and the status names the key.
- Dynamic credentials are never read (`dynamic=false`): each read would issue one, and its lease
  ends at its TTL without moving the digest, so the Secret would hold a dead credential. They're
  left out of the Secret and named in `status.dynamicKeys` and a Warning event
  (`DynamicKeysLeftOut`). Read them in the pod (the CSI provider with `dynamic: "true"`, or a
  client).
- **What reads it restarts when it changes**, as Infisical's reload annotation and Vault Secrets
  Operator's `rolloutRestartTargets` do: `spec.rolloutRestart: [{kind: Deployment, name: web}]`
  (Deployments, StatefulSets and DaemonSets of the RollSecret's namespace) get a new
  `roll.sh/restartedAt` on their pod template, as `kubectl rollout restart` does: only when the
  Secret's data changed, never when it's first made. A workload opts in, as Reloader's do: its
  `roll.sh/restart-on` annotation names the RollSecrets (comma-separated) that may restart it, so
  creating a RollSecret alone restarts nothing. Every target is tried; one that couldn't be
  restarted (gone, not opted in) is named in `status.pendingRestarts` (why: `status.restartError`),
  and tried again on each pass until it is; the Secret itself stays on its cheap path meanwhile.
- **Each namespace logs in as itself.** Outside the operator's own namespaces
  (`roll.namespaces`, default the release's), a RollSecret names a service account of its own
  namespace and an identity for it:
  ```yaml
  spec:
    environment: production
    serviceAccountName: app      # the operator requests a 10-minute token for apps/app
    identity: idn_…              # subject system:serviceaccount:apps:app
  ```
  So whoever may create a RollSecret in a namespace reaches only what that namespace's
  identities allow, never the operator's own identity or another team's (as Vault Secrets
  Operator's per-namespace auth and External Secrets' namespaced stores do).
- **A service account opts in.** The operator may request a token for any service account, so it
  logs in as one only when the service account's `roll.sh/rollsecrets` annotation names the
  RollSecret (names, comma-separated), or is `*`:
  ```
  kubectl annotate serviceaccount -n apps app roll.sh/rollsecrets=web
  ```
  Only whoever may edit the service account can grant it, as only a workload's owner can opt it in
  to restarts. So `create rollsecrets` in a namespace means "may act, through roll, as the service
  accounts there that opted in", never as all of them. The annotation is read on every pass:
  taking it away stops the RollSecret on the next one. A RollSecret whose service account hasn't
  opted in stops syncing and its Secret keeps what it had: its `Ready` condition is `False` with
  reason `ServiceAccountNotOptedIn`, `status.error` names the annotation to add, and a Warning event
  says the same (`kubectl describe rollsecret`).

Install with Helm, least privilege first: list the namespaces whose RollSecrets it keeps.

```
helm install roll-secrets sdk/kubernetes-operator/chart -n roll-system --create-namespace \
  --set roll.apiUrl=https://api.roll.example --set roll.identity=idn_… \
  --set 'watchNamespaces={apps,team-a}' --set 'roll.namespaces={apps}'
```

With `watchNamespaces` the chart grants a Role and a RoleBinding in each of those namespaces and
nothing cluster-wide, and the operator lists RollSecrets there alone (`ROLL_WATCH_NAMESPACES`): a
RollSecret anywhere else isn't touched. `roll.namespaces` then names which of them may use the
operator's own login (it defaults to the release's namespace, which isn't watched here); the rest
log in as their own service accounts (above).

Left out (the default, and every install before it), the operator keeps every namespace's
RollSecrets through a ClusterRole, which lets it read and write any Secret by name and request a
token for any service account in the cluster, `kube-system`'s too: the opt-in annotation is the
operator's check, not RBAC's. Keep it only for RollSecrets in namespaces you can't list ahead
(one team's cluster, namespaces made on demand).

(`roll.tokenSecret.name` instead of `roll.identity` takes a roll token from an existing Secret.)
Or plainly: `kubectl apply -f deploy/crd.yaml -f deploy/operator.yaml` after setting the API URL,
the identity and the token's audience in `deploy/operator.yaml`. The identity's issuer is the
cluster's service account issuer, its subject `system:serviceaccount:roll-system:roll-secrets-operator`.
roll fetches the issuer's keys over public HTTPS, so the cluster's issuer must be published (EKS,
GKE and AKS publish theirs); for a cluster whose issuer isn't, set `ROLL_TOKEN` to a roll token instead.

An in-cluster rolld over plain `http://` (`roll.apiUrl=http://rolld.roll.svc:7070`) is refused,
since the operator's token would cross the cluster network in the clear: set `roll.insecureHttp=true`
(`ROLL_INSECURE_HTTP=1`; the commented line in `deploy/operator.yaml`) on a network you trust.
`https://`, and loopback, need nothing.

Outside a cluster: `KUBE_API`, `KUBE_TOKEN` and `KUBE_CA_FILE` (the cluster's CA).

## Upgrading to service accounts that opt in

Before this release a RollSecret could log in as any service account of its namespace. After it,
a RollSecret with `spec.serviceAccountName` stops syncing until that service account opts in
(above); nothing is deleted, and each one says so in its status and an event. Before upgrading:

1. List the RollSecrets that name a service account:
   `kubectl get rollsecrets -A -o jsonpath='{range .items[?(@.spec.serviceAccountName)]}{.metadata.namespace} {.spec.serviceAccountName} {.metadata.name}{"\n"}{end}'`.
2. Annotate each service account with the RollSecrets that should use it:
   `kubectl annotate serviceaccount -n <namespace> <service account> roll.sh/rollsecrets=<name>,<name>`.
3. Apply the CRD (`kubectl apply -f chart/crds/rollsecrets.yaml`: Helm doesn't upgrade CRDs) for
   `status.conditions` and the `Ready` column, and the new ClusterRole (`get serviceaccounts`,
   `create events`; Helm does that, or `deploy/operator.yaml`). With the old CRD the condition is
   dropped, and `status.error` and the event still say it.

## The injector

`operator inject` runs the same image as a mutating admission webhook: it adds roll secrets' local
agent to each pod that asks for it, as a native sidecar, as Vault Agent Injector does. It holds no
roll credential and never calls roll: the sidecar logs in as the pod's own service account through
the identity the pod names. It needs Kubernetes 1.30 or later (native sidecars from 1.29, the
ValidatingAdmissionPolicy that holds its RBAC to the `caBundle` from 1.30).

```yaml
metadata:
  labels:
    secrets.roll.sh/inject: "true"             # in a namespace labelled secrets.roll.sh/injection=enabled
  annotations:
    secrets.roll.sh/identity: idn_…            # subject system:serviceaccount:<namespace>:<service account>
    secrets.roll.sh/environment: production
spec:
  securityContext: { runAsUser: 10001 }        # the agent runs as the app's user
```

The app gets `ROLL_AGENT_URL` and `ROLL_AGENT_TOKEN_FILE`; with `secrets.roll.sh/write: dotenv`
(or `json`) also `ROLL_SECRETS_FILE`, the folder as a file the agent rewrites when it changes. With
`secrets.roll.sh/template` (inline, 16 KiB at most) or `secrets.roll.sh/template-configmap:
NAME/KEY` that file is a template rendered (`{{ .DATABASE_URL | yaml }}`; filters `json`, `yaml`,
`shell`, `dotenv`, `base64`; `{{ range . }}{{ .Key }}={{ .Value | shell }}{{ end }}` over every key),
at `/run/roll/<secrets.roll.sh/template-output>`. More templates, `secrets.roll.sh/template.NAME`
(inline) or `secrets.roll.sh/template-configmap.NAME`, each render to `/run/roll/NAME` (32 files a pod at most,
`write`'s or `template`'s included; a pod with more is denied). `secrets.roll.sh/cert.NAME: CA:NAMES`
(`mesh:web.shop.svc.internal`) keeps a certificate from one of the project's CAs in
`/run/roll/NAME/` (`cert.pem`, `key.pem`, `chain.pem`; three of the 32), its key made in the pod and
the certificate renewed before it ends. Give the pod's identity the CA, not `write`: `roll secrets
identities add … --action read --action reveal --sign-ca mesh` signs under `mesh` and writes no
value, where `write` would let every annotated pod overwrite the environment's values
(docs/secrets.md, "Certificates", "A login kept for certificates").

`secrets.roll.sh/mode: init` (Vault's `agent-pre-populate-only`, for jobs and batch pods) adds the
agent as a plain init container instead (`roll secrets agent --once`): it writes the files once,
exits, and the app starts after; if a file can't be written the pod doesn't start. Nothing listens
(no `ROLL_AGENT_URL`, no token) and nothing is kept up to date: no change followed, no certificate
renewed, no lease renewed. So a `cert.NAME` in init mode needs `secrets.roll.sh/cert-lifetime`
(`7d`; longer than the pod runs): without it the pod is denied, since the CA's default (30 days)
would end under a pod that runs longer. It needs no native sidecars.
The injector runs no command after a render: an annotation can't run one in the app's container,
and signalling the app would need `shareProcessNamespace`, which shows each container's processes,
environment and files to the others (docs/secrets.md, "A Kubernetes injector"); have the app watch
its file or ask the agent. Containers that run
as different users share the agent's files only when the pod asks: through the group
`secrets.roll.sh/file-group` names, or the pod's `fsGroup` when `secrets.roll.sh/containers` lists
the containers that read. The token and the file are 0640 in that group, so anything in the group
can ask the agent for values, as with Vault Agent Injector. A pod of different users with no group,
or with an `fsGroup` and no list (a log shipper would get the group too), is denied, saying how to
opt in. A bad annotation is a denied pod whose message names it.

Anyone who may update `pods/ephemeralcontainers` in a namespace can add a container (`kubectl
debug`) to a running pod that mounts the agent's volume, whatever the pod's annotations say: treat
that permission as `pods/exec`. With `--set ephemeralContainersPolicy.enabled=true` (off by default)
the chart adds a ValidatingAdmissionPolicy that refuses an ephemeral container mounting the
injector's volumes or targeting the agent's container, and, in a pod the injector changed, one that
is privileged or adds `SYS_PTRACE` (or `ALL`), which could read the agent's memory in a pod with
`shareProcessNamespace`.

```
helm install roll-secrets-injector injector-chart -n roll-system --create-namespace \
  --set roll.apiUrl=https://api.roll.example
```

Or `kubectl apply -f deploy/injector.yaml` after setting `ROLL_API_URL` and `ROLL_INJECTOR_IMAGE`
in it. By default the injector makes its own CA at start and writes it into its own
`MutatingWebhookConfiguration` (RBAC on that one object only, and a ValidatingAdmissionPolicy that
refuses any change of its there but the `caBundle`), so it runs one replica; with
`certManager.enabled=true` cert-manager owns the certificate and the injector needs no RBAC (nor the
policy). Every
annotation and rule: docs/secrets.md, "A Kubernetes injector".

It's a mode of the operator rather than a module of its own because it shares the operator's
Kubernetes client, image and release, and needs nothing from roll's Go client.

## Images

Each `cli-v*` release pushes `ghcr.io/roll-sh/roll-secrets-operator` (this directory's
`Dockerfile`, built from `sdk/`: `docker build -f kubernetes-operator/Dockerfile .`) and the
sidecar's `ghcr.io/roll-sh/roll` (the release's own `roll`), for linux/amd64 and linux/arm64,
tagged with its version and `latest` (`.github/workflows/release-images.yml`). The charts default to
their `appVersion`'s images.

Tests: `go test ./...` (a fake Kubernetes API and a fake rolld; the injector's AdmissionReview
fixtures are in `testdata/`, and `ROLL_FIXTURES=write go test -run TestInjector` rewrites the
expected patch after a deliberate change).
