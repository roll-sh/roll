# roll secrets on each platform

This guide gets an environment's values into the place your code runs: CI, Kubernetes, a VM, a
Windows server, AWS Lambda, or your own machine.

On every platform that has an identity of its own, use a **workload identity**. The job, pod or
machine logs in with its own short-lived token, so no roll token sits in its settings, and a leaked
log can't reuse a login after a few minutes. Make the identity once, with the narrowest scope that
works:

```sh
roll secrets identities add <name> --for-env <environment> …
```

The rules are in the reference: ["Workload identities (OIDC)"](../secrets.md#workload-identities-oidc)
and ["AWS IAM"](../secrets.md#aws-iam). Where a platform has no identity, use a roll token with one
rule ([Getting started](getting-started.md), step 8).

The examples use `https://roll.example.com` for your roll's API, `shop` for the project and `idn_…`
for the identity's id, which `identities add` prints.

- [CI](#ci): [GitHub Actions](#github-actions), [GitLab CI](#gitlab-ci), [Azure
  Pipelines](#azure-pipelines)
- [Kubernetes](#kubernetes): [the operator](#the-operator), [the CSI provider](#the-csi-provider),
  [External Secrets Operator](#external-secrets-operator), [a sidecar](#a-sidecar)
- [A VM or a server](#a-vm-or-a-server): [AWS EC2](#aws-ec2), [Google Compute
  Engine](#google-compute-engine), [Azure VMs](#azure-vms), [bare metal](#bare-metal-and-on-premises)
- [Windows](#windows)
- [AWS Lambda](#aws-lambda)
- [Devices on a private network (EST)](#devices-on-a-private-network-est)
- [Local development](#local-development)

## CI

### GitHub Actions

1. Make an identity for the repository:

   ```sh
   roll secrets identities add ci --github acme/web --claim ref=refs/heads/* --for-env staging
   ```

   For production, narrow it to one branch: `--claim ref=refs/heads/main --for-env production`.

2. Put the environment into the job with roll's action:

   ```yaml
   permissions:
     id-token: write
   steps:
     - uses: roll-sh/roll/sdk/github-action@main
       with:
         api-url: https://roll.example.com
         identity: idn_…
         environment: staging
     - run: make test            # DATABASE_URL and the rest are in the environment
   ```

   The action masks every value before it prints anything. It leaves out a value whose name steers
   the runner's programs (`PATH`, `NODE_OPTIONS`…) and names it; `allow` sets one. Its other inputs
   (`token`, `export`, `client-id`, `scan`) are in ["GitHub Actions"](../secrets.md#github-actions).

Or use the CLI on the runner. With `ROLL_IDENTITY` set, `roll` logs in with the job's own token.
This job checks the environment and the repository before it runs the tests:

```yaml
jobs:
  test:
    runs-on: ubuntu-latest
    permissions: { id-token: write, contents: read }
    env: { ROLL_API_URL: https://roll.example.com, ROLL_IDENTITY: idn_…, ROLL_ENV: staging }
    steps:
      - uses: actions/checkout@v4
      # roll on the runner's PATH; then:
      - run: roll secrets check .env.example   # every key the code reads is set in staging
      - run: roll secrets scan .               # no stored value was committed
      - run: roll secrets health               # nothing expired, missing, exposed or in the browser
      - run: roll run -- npm test              # the tests get staging's values, never on disk
```

Each step sees only staging, because check, scan and health answer only what the identity can
read.

### GitLab CI

GitLab signs a job's token as `https://gitlab.com` (or your instance's URL), with the project and
the ref in its subject. GitLab.com signs for every project it hosts, so the subject must name your
project exactly.

1. Make an identity for the project's `main` branch:

   ```sh
   roll secrets identities add deploy --issuer https://gitlab.com \
     --subject project_path:acme/web:ref_type:branch:ref:main --for-env production
   ```

   The audience is your roll's API URL by default.

2. Ask GitLab for a token with that audience, in the variable `roll` reads:

   ```yaml
   deploy:
     id_tokens:
       ROLL_OIDC_TOKEN:
         aud: https://roll.example.com
     variables:
       ROLL_API_URL: https://roll.example.com
       ROLL_IDENTITY: idn_…
     script:
       - roll run -e production -- ./deploy.sh
   ```

To match GitLab's other claims (`/groups_direct`, `environment`), add `--claim`. See ["Claims"](../secrets.md#workload-identities-oidc).

To push values into GitLab's CI/CD variables instead, use the [`gitlab` sync](../secrets.md#gitlab).

### Azure Pipelines

Azure DevOps signs a pipeline's token as its organization, for Azure's own audience, with the
pipeline as its subject.

1. Make an identity for one pipeline. The organization's id is the GUID in
   `$(System.CollectionId)`:

   ```sh
   roll secrets identities add deploy --for-env production --audience api://AzureADTokenExchange \
     --issuer https://vstoken.dev.azure.com/<organization id> --subject p://acme/shop/deploy
   ```

   The dashboard's **New identity** has an Azure Pipelines choice that fills in the issuer and the
   audience.

2. Map the job's access token into the step, and `roll` asks Azure for the token itself:

   ```yaml
   variables:
     ROLL_API_URL: https://roll.example.com
     ROLL_IDENTITY: idn_…
   steps:
     - script: roll run --env production -- ./deploy.sh
       env:
         SYSTEM_ACCESSTOKEN: $(System.AccessToken)   # a secret: a script sees it only when mapped
   ```

For production, log in through a service connection instead, so its approvals and checks guard
the login. See ["Azure Pipelines"](../secrets.md#azure-pipelines).

### Other CI systems

- If the system gives the job an OIDC token, make an identity for its issuer and subject, and put
  the token in `ROLL_OIDC_TOKEN` (or a file named by `ROLL_OIDC_TOKEN_FILE`).
- Otherwise, use a roll token in the system's secret variables, as `ROLL_TOKEN`.
- `roll run` masks values in the job's log. On **Jenkins**, also set `ROLL_MASK=1` in the job's
  environment, or stdout reaches the log unmasked. See ["`roll secrets` and `roll run`"](../secrets.md#roll-secrets-and-roll-run).

## Kubernetes

Pick the way that fits what the pod needs:

| You want | Use |
| --- | --- |
| a Kubernetes Secret that follows the environment | [the operator](#the-operator) |
| files in the pod, and no Secret in etcd | [the CSI provider](#the-csi-provider) |
| to keep the External Secrets Operator you already run | [External Secrets Operator](#external-secrets-operator) |
| values over HTTP inside the pod, as on a VM, without writing the sidecar | [the injector](#the-injector) |
| values over HTTP inside the pod, with a sidecar you write | [a sidecar](#a-sidecar) |

The operator, the CSI provider and the sidecar (yours or the injector's) log in with a service
account's own token. roll
fetches the cluster's keys from its service account issuer. EKS, GKE and AKS publish theirs. For a
cluster whose issuer roll can't reach, pin its keys on the identity: `--jwks <(kubectl get --raw
/openid/v1/jwks)`.

The rules for all of them are in ["Kubernetes"](../secrets.md#kubernetes).

Their images are on ghcr.io (`roll-sh/roll`, `roll-sh/roll-secrets-operator`,
`roll-sh/roll-secrets-csi-provider`), for linux/amd64 and linux/arm64, published with each `cli-v*`
release and tagged with its version and `latest`. The charts default to the images of their own
version. ["Kubernetes"](../secrets.md#kubernetes) says how to check an image's build provenance.

### The operator

1. Make an identity for the operator's service account:

   ```sh
   roll secrets identities add k8s-operator --issuer <the cluster's issuer> \
     --subject system:serviceaccount:roll-system:roll-secrets-operator --for-env production
   ```

2. Install the operator, granted only the namespaces it keeps (a Role in each, nothing
   cluster-wide):

   ```sh
   helm install roll-secrets sdk/kubernetes-operator/chart -n roll-system --create-namespace \
     --set roll.apiUrl=https://roll.example.com --set roll.identity=idn_… \
     --set 'watchNamespaces={apps}' --set 'roll.namespaces={apps}'
   ```

   Left out, `watchNamespaces` keeps every namespace's RollSecrets through a ClusterRole (any
   Secret, a token for any service account): only for namespaces you can't list ahead.

3. Add a `RollSecret`. The operator keeps a Secret of the same name in step with the folder:

   ```yaml
   apiVersion: roll.sh/v1
   kind: RollSecret
   metadata:
     name: web
     namespace: apps
   spec:
     environment: production
     path: /api
   ```

Outside the operator's own namespace, a `RollSecret` logs in as a service account of its own
namespace, and `spec.rolloutRestart` restarts what reads the Secret. See the operator's
[README](../../sdk/kubernetes-operator/README.md).

### The CSI provider

1. Install the [Secrets Store CSI Driver](https://secrets-store-csi-driver.sigs.k8s.io) with your
   roll's API URL as its token audience:

   ```sh
   helm install csi-secrets-store secrets-store-csi-driver/secrets-store-csi-driver -n kube-system \
     --set "tokenRequests[0].audience=https://roll.example.com"
   ```

2. Install the provider:

   ```sh
   helm install roll-csi sdk/csi-provider/chart -n kube-system
   ```

3. Make an identity for the pod's service account:

   ```sh
   roll secrets identities add web --issuer <the cluster's issuer> --audience https://roll.example.com \
     --subject system:serviceaccount:default:web --for-env production
   ```

4. Add a `SecretProviderClass` with `provider: roll`, and mount it in the pod. Its parameters are
   in ["Kubernetes"](../secrets.md#kubernetes).

### External Secrets Operator

One command makes a token for the environment and folder, and prints the `Secret`, the
`SecretStore` and an `ExternalSecret`:

```sh
roll secrets -e production --path /api kubernetes --namespace shop | kubectl apply -f -
```

The dashboard's **Export** menu has the same, as "External Secrets Operator…". The cluster calls
roll, and roll never calls the cluster, so this works for a cluster with a private API server. See
["Pulling instead: External Secrets Operator"](../secrets.md#pulling-instead-external-secrets-operator).

### The injector

The injector adds the [sidecar below](#a-sidecar) to each pod that asks for it. It needs Kubernetes
1.30 or later.

1. Install it. It holds no roll credential, so it needs only roll's URL:

   ```sh
   helm install roll-secrets-injector sdk/kubernetes-operator/injector-chart -n roll-system \
     --create-namespace --set roll.apiUrl=https://roll.example.com
   ```

   To use cert-manager for the webhook's certificate, add `--set certManager.enabled=true`.
   Without a chart: set `ROLL_API_URL` and `ROLL_INJECTOR_IMAGE` in
   `sdk/kubernetes-operator/deploy/injector.yaml`, then `kubectl apply -f` it.

2. Label each namespace whose pods may ask:

   ```sh
   kubectl label namespace shop secrets.roll.sh/injection=enabled
   ```

3. Make an identity for the pod's service account. Its audience is roll's URL:

   ```sh
   roll secrets identities add web --issuer <the cluster's issuer> --audience https://roll.example.com \
     --subject system:serviceaccount:shop:web --for-env production
   ```

4. Add the label and the annotations to the pod template, and a `runAsUser` (the agent runs as the
   app's user). If the pod's containers run as different users, give the pod an `fsGroup` and
   list the containers that read in `secrets.roll.sh/containers` (or name the group they share in
   `secrets.roll.sh/file-group`): the agent shares its files with that group (0640), so every
   container with the group can ask it for values. With an `fsGroup` and no list, such a pod is
   denied: a sidecar someone else added would get the group too.

   ```yaml
   template:
     metadata:
       labels:
         secrets.roll.sh/inject: "true"
       annotations:
         secrets.roll.sh/identity: idn_…
         secrets.roll.sh/environment: production
         secrets.roll.sh/write: dotenv      # optional: also /run/roll/secrets.env
     spec:
       serviceAccountName: web
       securityContext: { runAsUser: 10001 }
   ```

   For a file in your app's own format, use a template instead of `write`. Each tag names a key
   of the agent's folder, with a filter that escapes the value for where it goes (`json`, `yaml`,
   `shell`, `dotenv`, `base64`):

   ```yaml
       annotations:
         secrets.roll.sh/template: |
           database:
             url: {{ .DATABASE_URL | yaml }}
         secrets.roll.sh/template-output: config.yaml   # /run/roll/config.yaml
   ```

   A longer template goes in a ConfigMap: `secrets.roll.sh/template-configmap: web-templates/config.yaml.tmpl`.
   `{{ range . }}…{{ end }}` repeats for every key of the folder, sorted, with `{{ .Key }}` and
   `{{ .Value }}`. For more files, add `secrets.roll.sh/template.NAME` (or
   `template-configmap.NAME`); each renders to `/run/roll/NAME`:

   ```yaml
         secrets.roll.sh/template.app.env: |
           {{ range . }}export {{ .Key }}={{ .Value | shell }}
           {{ end }}
         secrets.roll.sh/template-configmap.nginx.conf: web-templates/nginx.conf.tmpl
   ```

   The agent rewrites the files when the folder changes. The injector runs no command after that
   (["A Kubernetes injector"](../secrets.md#a-kubernetes-injector) says why), so an app that loads a
   file at start watches `/run/roll` for it to be replaced, or reads values from the agent.

   For a TLS certificate from one of the project's CAs (mTLS between services), add
   `secrets.roll.sh/cert.NAME`: the agent makes the key in the pod and keeps `cert.pem`, `key.pem`
   and `chain.pem` in `/run/roll/NAME/`, renewed before the certificate ends. Add the CA to the
   identity with `--sign-ca mesh` (`roll secrets identities add … --for-env production --action
   read --action reveal --sign-ca mesh`): its pods sign under that CA and write no value. Don't give
   it `--action write`, which would let every pod overwrite the environment's values
   (["A login kept for certificates"](../secrets.md#certificates)):

   ```yaml
         secrets.roll.sh/cert.tls: mesh:web.shop.svc.internal   # CA:NAMES, in /run/roll/tls/
   ```

   For a Job or a batch pod that reads its files once, add `secrets.roll.sh/mode: init`: the agent
   writes the files before the app starts and exits, and nothing runs beside the app. Nothing is
   kept up to date after that (no changes, no certificate or lease renewals), and the app gets no
   `ROLL_AGENT_URL`: it reads the files. A certificate then needs
   `secrets.roll.sh/cert-lifetime` (`7d`), longer than the pod runs.

5. Read values from the app as on a VM ([step 4](#a-vm-or-a-server)), with the token file and
   address the app's environment names:

   ```sh
   curl -sH "X-Roll-Token: $(cat $ROLL_AGENT_TOKEN_FILE)" $ROLL_AGENT_URL/secrets/DATABASE_URL
   ```

A pod with a bad annotation isn't created, and the message names the annotation:
`kubectl describe replicaset` or the Deployment's events show it. Every annotation and rule is in
["A Kubernetes injector"](../secrets.md#a-kubernetes-injector).

### A sidecar

The local agent runs beside the app in the pod, as a native sidecar. It logs in as the pod's
service account, with a projected token for the audience `roll`:

```sh
roll secrets identities add web --issuer <the cluster's issuer> --audience roll \
  --subject system:serviceaccount:shop:web --for-env production
```

The agent's token file sits in a volume that only the pod's two containers share, and both
containers run as one user so the app can read it.

```yaml
spec:
  serviceAccountName: web
  securityContext: { runAsUser: 10001, runAsGroup: 10001 }
  volumes:
    - name: roll-oidc
      projected:
        sources:
          - serviceAccountToken: { audience: roll, expirationSeconds: 3600, path: token }
    - name: roll-agent
      emptyDir: { medium: Memory }
  initContainers:
    - name: roll-secrets-agent
      image: ghcr.io/roll-sh/roll:latest       # or a version (0.3.0), or any image with the roll binary
      restartPolicy: Always                    # a native sidecar: up before the app starts
      args: [secrets, -p, shop, -e, production, agent, --token-file, /run/roll/agent-token, --prefetch, "production:/"]
      env:
        - { name: ROLL_API_URL, value: https://roll.example.com }
        - { name: ROLL_IDENTITY, value: idn_… }
        - { name: ROLL_OIDC_TOKEN_FILE, value: /var/run/secrets/roll/token }
      volumeMounts:
        - { name: roll-oidc, mountPath: /var/run/secrets/roll, readOnly: true }
        - { name: roll-agent, mountPath: /run/roll }
  containers:
    - name: web
      image: shop/web
      volumeMounts:
        - { name: roll-agent, mountPath: /run/roll, readOnly: true }
```

The kubelet's `httpGet` probes come from the node, which can't reach the pod's `127.0.0.1`. To
probe the agent, use an `exec` probe: `[roll, secrets, agent, --health]`. The app reads values as
on a VM (next section), or from files the agent renders (`--render TEMPLATE=OUT`, next section).

## A VM or a server

The local agent, `roll secrets agent`, answers the app's requests for values on `127.0.0.1:2773`,
from a cache that follows changes in roll. It's part of the `roll` binary. Its rules are in ["A
local agent"](../secrets.md#a-local-agent).

1. Install `roll` ([Getting started](getting-started.md), step 1).
2. Set the machine up to log in as itself: [AWS EC2](#aws-ec2), [Google Compute
   Engine](#google-compute-engine), [Azure VMs](#azure-vms) or [bare
   metal](#bare-metal-and-on-premises).
3. Run the agent as a systemd unit, as the app's own user (the agent's token file is 0600):

   ```ini
   [Unit]
   Description=roll secrets agent
   After=network-online.target

   [Service]
   Environment=ROLL_API_URL=https://roll.example.com ROLL_IDENTITY=idn_…
   ExecStart=/usr/local/bin/roll secrets -p shop -e production agent --token-file /run/roll/agent-token --prefetch production:/
   User=shop
   RuntimeDirectory=roll
   Restart=always

   [Install]
   WantedBy=multi-user.target
   ```

4. Read a value from the app, with the request token from the file:

   ```sh
   curl -sH "X-Roll-Token: $(cat /run/roll/agent-token)" http://127.0.0.1:2773/secrets/DATABASE_URL
   ```

   `GET /secrets?env=production&path=/` answers a whole folder as JSON.

   For an app that reads only files, the agent renders them and rewrites them when the folder
   changes, then runs a command once a burst of changes settles (here, asking the app to reload;
   no shell unless you write one):

   ```ini
   ExecStart=/usr/local/bin/roll secrets -p shop -e production agent --token-file /run/roll/agent-token \
     --render /etc/shop/app.env.tmpl=/run/roll/app.env --render /etc/shop/db.yaml.tmpl=/run/roll/db.yaml \
     --on-render "curl -fsS -X POST http://127.0.0.1:8080/-/reload"
   ```

   A template's tags name keys with a filter for where the value goes (`{{ .DATABASE_URL | yaml
   }}`), or repeat for every key (`{{ range . }}export {{ .Key }}={{ .Value | shell }}{{ end }}`).
   The rules: ["A local agent"](../secrets.md#a-local-agent).

5. For a TLS certificate from one of the project's CAs, add `--cert CA:NAMES=DIR`. The agent makes
   the key on the machine, writes `cert.pem`, `key.pem` and `chain.pem` in `DIR`, and renews the
   certificate before it ends, running `--on-render` after each renewal. Add the CA to the
   machine's identity with `--sign-ca mesh` (not `--action write`): it signs under that CA and
   writes no value (["A login kept for certificates"](../secrets.md#certificates)).

   ```ini
   ExecStart=/usr/local/bin/roll secrets -p shop agent --token-file /run/roll/agent-token \
     --cert mesh:api.svc.internal=/run/roll/tls --on-render "curl -fsS -X POST http://127.0.0.1:8080/-/reload"
   ```

   For a job that only needs its files, `--once` writes every file and exits (0 once all are
   written). Nothing is renewed or followed after that.

To start a single process with its values instead of running the agent, use `roll run` in the
process's unit. It logs in the same way.

### AWS EC2

Make an identity for the instance profile's role. Nothing else is needed on the instance: `roll`
signs the login with the instance's own credentials.

```sh
roll secrets identities add web --aws arn:aws:iam::123456789012:role/web --for-env production
```

The same works for an ECS task role, EKS's IRSA or Pod Identity. See ["AWS IAM"](../secrets.md#aws-iam).

### Google Compute Engine

Google signs for everyone, so the subject is the service account's numeric unique id:

```sh
gcloud iam service-accounts describe web@acme.iam.gserviceaccount.com --format='value(uniqueId)'
roll secrets identities add web --issuer https://accounts.google.com --subject 104…1 --for-env production
```

On the VM, set `ROLL_IDENTITY_KIND=gcp` next to `ROLL_IDENTITY` in the unit's `Environment=`. See
["On a VM"](../secrets.md#on-a-vm).

### Azure VMs

1. Register an application in Entra ID with an Application ID URI, for example
   `api://roll-secrets`. Entra issues tokens only for a resource it knows.
2. Make an identity for the VM's managed identity, by its object id:

   ```sh
   roll secrets identities add web --issuer https://sts.windows.net/<tenant id>/ \
     --subject <object id> --audience api://roll-secrets --for-env production
   ```

3. On the VM, set `ROLL_IDENTITY_KIND=azure` and `ROLL_OIDC_AUDIENCE=api://roll-secrets` next to
   `ROLL_IDENTITY`. For a user-assigned identity, also set `ROLL_AZURE_CLIENT_ID`.

See ["On a VM"](../secrets.md#on-a-vm).

### Bare metal and on premises

No platform vouches for the machine, so an admin does, once per machine, with a bootstrap token.
The machine then keeps its own short-lived credential.

1. Make a machine identity:

   ```sh
   roll secrets identities add racks --machine --for-env production
   ```

2. Make a bootstrap token for each machine. It's shown once, works once, and expires after 10
   minutes by default:

   ```sh
   roll secrets identities bootstrap idn_…
   ```

   Hand it to the machine's provisioning (cloud-init, Ansible), never to a repository.

3. Put the token in a file the unit reads only on its first start:

   ```ini
   [Service]
   Environment=ROLL_API_URL=https://roll.example.com ROLL_IDENTITY=idn_…
   # /etc/roll/bootstrap.env holds ROLL_BOOTSTRAP_TOKEN=rlbt_…; a new token re-enrolls the machine.
   EnvironmentFile=-/etc/roll/bootstrap.env
   ExecStart=/usr/local/bin/roll secrets -p shop -e production agent --token-file /run/roll/agent-token
   User=shop
   StateDirectory=roll
   RuntimeDirectory=roll
   ```

The first login exchanges the token for a machine credential, which `roll` keeps in the unit's
state directory and replaces on its own. A token or credential used twice revokes the machine. If
you set `ROLL_MACHINE_CREDENTIAL_FILE` instead, put it in a directory only the unit's user can
write, never a shared one such as `/tmp`: `roll` refuses a file (or its lock) that another user
owns or can write. See
["On a VM"](../secrets.md#on-a-vm).

## Windows

1. Install `roll` for the whole machine, from an administrator's PowerShell. The service can't run
   a `roll.exe` from your profile:

   ```powershell
   & ([scriptblock]::Create((irm https://roll.sh/install.ps1))) -System
   ```

   `winget install --scope machine` and `scoop install -g` work too.

2. Install the local agent as a service, with the login it should use. This example uses a roll
   token. On an Azure VM or bare metal, set the variables from [A VM or a server](#a-vm-or-a-server)
   instead:

   ```powershell
   $env:ROLL_TOKEN = "rlt_…"   # roll secrets tokens create agent --for-env production
   roll --api https://roll.example.com secrets -p shop -e production agent --install-service --prefetch production:/ --token-reader "IIS AppPool\shop"
   sc.exe query roll-secrets-agent
   ```

   `--token-reader` names the account that may read the request token: the app's.

   If someone else made `%ProgramData%\roll` or `%ProgramData%\roll\agent`, the command refuses
   to write there. Remove the directory as an administrator, then run the command again.

3. The app reads values from `http://127.0.0.1:2773`, with the contents of
   `%ProgramData%\roll\agent\agent-token` as its `X-Roll-Token` header.

To remove the service, run `roll secrets agent --uninstall-service`. It stops the service and
deletes its login. The token file stays.

For what the service runs as and where it keeps its files, see ["A local
agent"](../secrets.md#a-local-agent). For what else works differently on Windows, see ["On
Windows"](../secrets.md#on-windows).

## AWS Lambda

roll's Lambda extension answers the function's values on `127.0.0.1:2773`, from a cache. It logs in
as a workload identity with a token STS signs for the function's own role, so the function holds
no roll token.

1. Build the layer and publish the zip that matches the function's architecture:

   ```sh
   cd sdk/lambda-extension && make
   aws lambda publish-layer-version --layer-name roll-secrets-arm64 \
     --zip-file fileb://layer-arm64.zip --compatible-architectures arm64
   ```

2. Turn on outbound identity federation for the account, let the function's role call
   `sts:GetWebIdentityToken` for your roll's audience, and make an identity for the role. The
   steps are in the extension's [README](../../sdk/lambda-extension/README.md), "A workload
   identity through AWS STS".

3. Attach the layer and set the variables. `--environment` replaces all the function's
   variables, so list every one it needs:

   ```sh
   aws lambda update-function-configuration --function-name orders \
     --layers arn:aws:lambda:eu-west-1:111122223333:layer:roll-secrets-arm64:1 \
     --environment 'Variables={ROLL_API_URL=https://roll.example.com,ROLL_IDENTITY=idn_…,ROLL_ENV=production,ROLL_PREFETCH=production:/}'
   ```

4. In the function, read `http://127.0.0.1:2773/secrets/{KEY}` with the header `X-Roll-Token:
   $AWS_SESSION_TOKEN`.

The extension's API and caching are in ["AWS Lambda"](../secrets.md#aws-lambda).

## Devices on a private network (EST)

Routers, Wi-Fi clients, IoT devices and printers that speak EST (RFC 7030) get certificates from a
project's CA with an enrolment binding: an id and a password, sent with HTTP Basic. A binding is a
one-time code: it enrols one device, which then renews with it. The device keeps its private key.
The examples use a CA named `devices` for `dev.internal`, whose id is `ca_example`.

1. Make one code for each device, with only the names they need and an end:

   ```sh
   roll secrets cas est add devices --name printers.dev.internal --days 30 --label floor-3 \
     --count 20 --out floor-3.csv
   ```

   `floor-3.csv` is a new file only you can read, with one line per device:
   `username,password,base`. The codes aren't shown again. For a single device, leave out `--count`
   and `--out`: in a terminal it prints the EST base, the username (`est_…`) and the password, once.
   roll prints codes only to a terminal; in a script, use `--out`.

2. Give each device the base and its own username and password. Most devices take the base
   `https://roll.example.com/v1/secrets/est/ca_example`. A device that builds RFC 7030's path itself
   takes the host and the label `ca_example`, and works where rolld serves its host's root
   (`https://roll.example.com/.well-known/est/ca_example`).

   By hand, with curl and OpenSSL:

   ```sh
   base=https://roll.example.com/v1/secrets/est/ca_example
   # The CA's certificate, to trust (no credential).
   curl -s "$base/cacerts" | openssl base64 -d | openssl pkcs7 -inform DER -print_certs -out ca.pem
   # The device's key and CSR; only the key and the subjectAltName names are read.
   openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout p1.key \
     -subj /CN=p1.printers.dev.internal -addext subjectAltName=DNS:p1.printers.dev.internal \
     -outform DER | openssl base64 > p1.csr.b64
   curl -s --user "est_example:$EST_PASSWORD" -H 'Content-Type: application/pkcs10' \
     --data-binary @p1.csr.b64 "$base/simpleenroll" | openssl base64 -d \
     | openssl pkcs7 -inform DER -print_certs -out p1.pem
   openssl verify -CAfile ca.pem p1.pem
   ```

3. Before the certificate ends (30 days, or the CA's `max_days` if shorter), the device renews it
   with `simplereenroll`, the same names, the same binding and the same key: the CSR's signature
   proves the device holds the key, which the password alone doesn't. A renewal takes no use, and
   revokes the certificate it renews: install the new one as soon as it arrives
   ([EST](../secrets.md#est)).

   ```sh
   openssl req -new -key p1.key -subj /CN=p1.printers.dev.internal \
     -addext subjectAltName=DNS:p1.printers.dev.internal -outform DER | openssl base64 > p1.csr.b64
   curl -s --user "est_example:$EST_PASSWORD" -H 'Content-Type: application/pkcs10' \
     --data-binary @p1.csr.b64 "$base/simplereenroll" | openssl base64 -d \
     | openssl pkcs7 -inform DER -print_certs -out p1.pem
   ```

   For devices that make a new key on every renewal, make the binding with `--allow-new-key`; the
   password is then the only proof that a renewal comes from the device. Or put your own mutual-TLS
   proxy in front: the device then renews with its certificate, onto any key
   ([Behind your own TLS proxy](../secrets.md#est)).

4. Delete `floor-3.csv` once the devices have enrolled. Keep the bindings: a spent code enrols
   nothing more, but its device renews with it. If a password leaks, revoke its binding:
   `roll secrets cas est rm devices est_example`. Its device can't renew after that; give it a new
   code. Certificates the binding issued stay valid until they end; revoke one with
   `roll secrets cas revoke devices SERIAL`.

   A device that must enrol again and again with one password (a lab bench that wipes itself) takes
   a binding made with `--uses N` or `--reusable`.

The rules are in ["EST"](../secrets.md#est).

## Local development

Run the dev server with its values in its environment. Nothing is written to disk:

```sh
roll run -- npm run dev
```

When `roll run` doesn't fit the tool, use one of these:

- **A tool that reads only a `.env` file** (Next.js, Vite, Prisma, Compose's `env_file`): mount a
  `.env` that's never on disk. Each read of it gets the current values:

  ```sh
  roll secrets mount .env -e development    # in one terminal; Ctrl-C removes it
  npx prisma migrate dev                    # in another
  ```

  A value whose name steers this machine's programs (`PATH`, `NODE_OPTIONS`…) is left out of it
  and named, as `roll run` leaves it out; `--allow NAME` serves one. It doesn't work on Windows.
  See ["A local `.env`"](../secrets.md#a-local-env).
- **Several apps on one machine**: run `roll secrets agent` and read values over HTTP, as on a VM.
  See [A VM or a server](#a-vm-or-a-server).
- **Your shell**: with direnv, put `eval "$(roll secrets export --format shell)"` in the
  directory's `.envrc`. The same names are left out of it; add `--allow NAME` to export one. See
  ["The shell"](../secrets.md#the-shell).
- **Docker builds and Compose**: run them under `roll run`. See ["Docker builds and
  Compose"](../secrets.md#docker-builds-and-compose).
- **A committed config with no values**: write `roll://` references in it and run with `roll run
  --env-file`. See ["References in files"](../secrets.md#references-in-files).
- **VS Code**: the extension shows which environments set each variable and moves values from a
  `.env` into roll. See ["VS Code"](../secrets.md#vs-code).
- **Working offline**: `roll run --fallback FILE` starts from an encrypted copy when roll can't be
  reached. See ["Running through an outage"](../secrets.md#running-through-an-outage).
