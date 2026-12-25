import type { Identity } from "@/lib/secrets-api";
import { ciSnippets, GITHUB, GITLAB, isCommit } from "@/lib/secrets-ci";
import { GITHUB_REPO } from "@/lib/own-stars";
import { signOf, type SignId } from "./signs";

/** What every line is written for: this project, the environment and folder picked, who signs in. */
export type At = {
  api: string;
  project: string;
  env: string;
  /** With its first slash; "/" is the top. */
  path: string;
  /** The one that signs in, once somebody picked or made it. */
  who?: Identity;
  /** One of the project's own names, so the example is about something that's there. */
  key: string;
  install: string;
  windows: string;
  /** The one this roll runs, where that's known. */
  commit?: string | null;
};
/** A line of what to do. `code` in several versions is a choice between them. */
export type Step = { say: string; code?: string | readonly (readonly [name: string, code: string])[]; /** Let something in here: with its own sign-in, with a key roll makes, or one that only looks for leaks. */ sign?: SignId | "token" | "scan"; /** What it needs isn't to be had anywhere but in roll's repository. */ source?: { folder: string; says: string }; /** What isn't seen from the code. */ note?: string };
export type Mark = "github" | "gitlab" | "kubernetes" | "docker" | "node" | "python" | "go" | "java" | "dotnet" | "ruby" | "terminal" | "file" | "server" | "cloud" | "globe" | "key" | "shield" | "code" | "webhook"
  | "vercel" | "netlify" | "render" | "fly" | "railway" | "digitalocean" | "cloudflare" | "supabase" | "vault" | "terraform" | "circleci" | "bitbucket" | "google"
  | "database" | "people" | "service" | "postgres" | "mysql" | "redis" | "mongodb" | "rabbitmq" | "clickhouse" | "elasticsearch" | "opensearch" | "cassandra" | "snowflake" | "auth0" | "databricks" | "datadog" | "jenkins" | "okta" | "paddle" | "sonarqube" | "prismacloud";
export type Way = { id: string; name: string; mark: Mark; group: Group; /** What else somebody would type to find it. */ also?: string; steps: (at: At) => readonly Step[] };
export const groups = ["Your computer", "CI", "Servers", "From code"] as const;
export type Group = (typeof groups)[number];

/** As a shell takes it: a name with a space or a quote in it stays one word. */
export const word = (s: string) => (/^[\w./:@%+=-]+$/.test(s) ? s : `'${s.replaceAll("'", `'\\''`)}'`);
const NOBODY = "idn_…";
const id = (at: At) => at.who?.id ?? NOBODY;
const inPath = (at: At, flag = " --path ") => (at.path === "/" ? "" : flag + word(at.path));
const run = (at: At, command: string) => `roll run -p ${word(at.project)} -e ${at.env}${inPath(at)} -- ${command}`;
const SOURCE = `https://github.com/${GITHUB_REPO}`;
const clone = `git clone ${SOURCE} && cd roll`;
/** The agent on 127.0.0.1, kept running by systemd. The machine's own login is kept in its state directory. */
const unit = (at: At) => `[Unit]
Description=roll secrets agent
After=network-online.target

[Service]
Environment=ROLL_API_URL=${at.api} ROLL_IDENTITY=${id(at)} ROLL_IDENTITY_KIND=machine
EnvironmentFile=-/etc/roll/bootstrap.env
ExecStart=/usr/local/bin/roll secrets -p ${word(at.project)} -e ${at.env} agent --token-file /run/roll/agent-token --prefetch ${at.env}:${at.path}
User=shop
StateDirectory=roll
RuntimeDirectory=roll
Restart=always

[Install]
WantedBy=multi-user.target`;
const ask = (at: At, token = "$(cat /run/roll/agent-token)") => `curl -sH "X-Roll-Token: ${token}" \\\n  "http://127.0.0.1:2773/secrets/${at.key}?env=${at.env}${at.path === "/" ? "" : "&path=" + at.path}"`;

/** CI's lines, made where today's are (`lib/secrets-ci.ts`), for one that isn't let in yet too. */
const ci = (at: At, issuer: string) => ciSnippets(at.who ?? { id: NOBODY, issuer, audience: at.api }, { api: at.api, env: at.env, install: at.install, commit: at.commit });

function fromCode(name: string, mark: Mark, also: string, reads: (key: string) => string, start: string, client: (at: At) => string, folder: string, says: string): Way {
  return {
    id: mark,
    name,
    mark,
    group: "From code",
    also,
    steps: (at) => [
      { say: "Start it with them", code: run(at, start) },
      { say: "Read one", code: reads(at.key) },
      { say: "Or read them while it runs", code: client(at), source: { folder, says } },
      { say: "That needs a key", sign: "token" },
      { say: "Give it these", code: `ROLL_API_URL=${at.api}\nROLL_PROJECT=${word(at.project)}\nROLL_TOKEN=…` },
    ],
  };
}

export const ways: readonly Way[] = [
  {
    id: "terminal",
    name: "Terminal",
    mark: "terminal",
    group: "Your computer",
    also: "cli shell local run install login windows mac linux npm",
    steps: (at) => [
      { say: "Once on this computer", code: [["macOS, Linux", `${at.install}\nroll login ${at.api}`], ["Windows", `${at.windows}\nroll login ${at.api}`]] },
      { say: "Once in your code's folder", code: `roll secrets setup -p ${word(at.project)} -e ${at.env}${inPath(at)}` },
      { say: "Start anything with them", code: "roll run -- npm run dev" },
      { say: "Restart it when one changes", code: "roll run --watch -- npm run dev" },
    ],
  },
  {
    id: "env",
    name: "A .env file",
    mark: "file",
    group: "Your computer",
    also: "dotenv next vite prisma mount direnv",
    steps: (at) => [
      { say: "In one terminal. Each read of it gets what's in roll now, and nothing is on your disk", code: `roll secrets mount .env -p ${word(at.project)} -e ${at.env}${inPath(at)}` },
      { say: "In another", code: "npm run dev" },
      { say: "With direnv, in .envrc", code: `eval "$(roll secrets export --format shell -p ${word(at.project)} -e ${at.env}${inPath(at)})"` },
    ],
  },
  {
    id: "docker",
    name: "Docker",
    mark: "docker",
    group: "Your computer",
    also: "compose build container image",
    steps: (at) => [
      { say: "Compose: name what it needs, without values", code: `services:\n  api:\n    environment: [${at.key}]` },
      { say: "Start it", code: run(at, "docker compose up") },
      { say: "A build that needs one", code: `# syntax=docker/dockerfile:1\nRUN --mount=type=secret,id=key,env=${at.key} npm ci` },
      { say: "It isn't in the image afterwards", code: run(at, `docker build --secret id=key,env=${at.key} .`) },
    ],
  },
  {
    id: "github",
    name: "GitHub Actions",
    mark: "github",
    group: "CI",
    also: "workflow action deploy",
    steps: (at) => [
      { say: "Let the repository in", sign: "github" },
      { say: "In the workflow", code: ci(at, GITHUB).map((s, i) => [i ? "With roll run" : "With the action", at.path === "/" ? s.text : i ? s.text.replace(` --env ${at.env}`, ` --env ${at.env} --path ${word(at.path)}`) : s.text.replace(`      environment: ${at.env}`, `      environment: ${at.env}\n      path: ${at.path}`)] as const), note: isCommit(at.commit) ? "The action is used at the commit this roll runs, so it only changes when you change it" : "With @main the action changes whenever we change it. Put a commit of ours there instead to keep it as you read it" },
    ],
  },
  {
    id: "gitlab",
    name: "GitLab CI",
    mark: "gitlab",
    group: "CI",
    also: "pipeline",
    steps: (at) => [
      { say: "Let the project in", sign: "gitlab" },
      { say: "In .gitlab-ci.yml", code: ci(at, GITLAB)[0]?.text.replace(` --env ${at.env}`, ` --env ${at.env}${inPath(at)}`) },
    ],
  },
  {
    id: "azure",
    name: "Azure Pipelines",
    mark: "cloud",
    group: "CI",
    also: "devops microsoft",
    steps: (at) => [
      { say: "Let the pipeline in", sign: "azure" },
      { say: "In azure-pipelines.yml", code: ci(at, "https://vstoken.dev.azure.com/")[0]?.text.replace(` --env ${at.env}`, ` --env ${at.env}${inPath(at)}`) },
    ],
  },
  {
    id: "ci",
    name: "Another CI",
    mark: "key",
    group: "CI",
    also: "jenkins circleci bitbucket buildkite travis teamcity token",
    steps: (at) => [
      { say: "Make it a key, and keep it in the CI's own secrets as ROLL_TOKEN", sign: "token" },
      { say: "In the job", code: `export ROLL_API_URL=${at.api} ROLL_PROJECT=${word(at.project)}\n${at.install}\n${run(at, "make test").replace("roll run", "~/.local/bin/roll run")}` },
      { say: "On Jenkins, so values stay out of the log", code: "export ROLL_MASK=1" },
    ],
  },
  {
    id: "oidc",
    name: "Anything with OIDC",
    mark: "shield",
    group: "CI",
    also: "openid circleci bitbucket terraform cloud buildkite keycloak entra token issuer",
    steps: (at) => [
      { say: "Let it in", sign: "oidc" },
      { say: "Where it runs", code: `export ROLL_API_URL=${at.api} ROLL_IDENTITY=${id(at)}\nexport ROLL_OIDC_TOKEN=…   # the token it was given\n${run(at, "./deploy.sh")}` },
    ],
  },
  {
    id: "hook",
    name: "Git server",
    mark: "shield",
    group: "CI",
    also: "pre-receive hook scan leak github enterprise gitlab push",
    steps: (at) => [
      { say: "A key that can only look for leaks", sign: "scan" },
      { say: "As the pre-receive hook. A push with one of your values in it is refused", code: `#!/bin/sh\nexport ROLL_API_URL=${at.api} ROLL_PROJECT=${word(at.project)}\nexport ROLL_TOKEN=…\nexec roll secrets scan --pre-receive` },
    ],
  },
  {
    id: "kubernetes",
    name: "Kubernetes",
    mark: "kubernetes",
    group: "Servers",
    also: "k8s operator helm rollsecret eks gke aks cluster",
    steps: (at) => [
      { say: "Let roll's operator in", sign: "operator" },
      { say: "Install it, with the namespaces it may write to", code: `${clone}\nhelm install roll-secrets sdk/kubernetes-operator/chart -n roll-system --create-namespace \\\n  --set roll.apiUrl=${at.api} --set roll.identity=${id(at)} \\\n  --set 'watchNamespaces={apps}' --set 'roll.namespaces={apps}'` },
      { say: "Say which ones. It keeps a Kubernetes Secret of this name up to date", code: `apiVersion: roll.sh/v1\nkind: RollSecret\nmetadata:\n  name: web\n  namespace: apps\nspec:\n  environment: ${at.env}\n  path: ${at.path}` },
    ],
  },
  {
    id: "csi",
    name: "Kubernetes, as files",
    mark: "kubernetes",
    group: "Servers",
    also: "k8s csi driver mount volume secretproviderclass",
    steps: (at) => [
      { say: "Let the pod in", sign: "pod" },
      { say: "Install the driver and roll's part of it", code: `helm repo add secrets-store-csi-driver https://kubernetes-sigs.github.io/secrets-store-csi-driver/charts\nhelm install csi-secrets-store secrets-store-csi-driver/secrets-store-csi-driver -n kube-system \\\n  --set "tokenRequests[0].audience=${at.api}"\n${clone}\nhelm install roll-csi sdk/csi-provider/chart -n kube-system --set apiUrl=${at.api}` },
      { say: "Say which ones, and mount it in the pod", code: `apiVersion: secrets-store.csi.x-k8s.io/v1\nkind: SecretProviderClass\nmetadata:\n  name: web\nspec:\n  provider: roll\n  parameters:\n    identity: ${id(at)}\n    environment: ${at.env}\n    path: ${at.path}` },
    ],
  },
  {
    id: "injector",
    name: "Kubernetes, beside the app",
    mark: "kubernetes",
    group: "Servers",
    also: "k8s injector sidecar annotation vault agent",
    steps: (at) => [
      { say: "Let the pod in", sign: "pod" },
      { say: "Install the injector, and turn it on for a namespace", code: `${clone}\nhelm install roll-secrets-injector sdk/kubernetes-operator/injector-chart -n roll-system \\\n  --create-namespace --set roll.apiUrl=${at.api}\nkubectl label namespace default secrets.roll.sh/injection=enabled` },
      { say: "In the pod's template", code: `metadata:\n  labels:\n    secrets.roll.sh/inject: "true"\n  annotations:\n    secrets.roll.sh/identity: ${id(at)}\n    secrets.roll.sh/environment: ${at.env}${at.path === "/" ? "" : `\n    secrets.roll.sh/path: ${at.path}`}\n    secrets.roll.sh/write: dotenv   # /run/roll/secrets.env\nspec:\n  serviceAccountName: web\n  securityContext: { runAsUser: 10001 }` },
    ],
  },
  {
    id: "external-secrets",
    name: "External Secrets",
    mark: "kubernetes",
    group: "Servers",
    also: "k8s eso operator secretstore",
    steps: (at) => [{ say: "Makes a key for this environment, and what your operator needs", code: `roll secrets -p ${word(at.project)} -e ${at.env}${inPath(at)} kubernetes --namespace shop \\\n  | kubectl apply -f -` }],
  },
  {
    id: "aws",
    name: "AWS",
    mark: "cloud",
    group: "Servers",
    also: "ec2 ecs fargate eks irsa role amazon",
    steps: (at) => [
      { say: "Let its role in", sign: "aws" },
      { say: "Start it with them. The machine signs in with its own role", code: `export ROLL_API_URL=${at.api} ROLL_IDENTITY=${id(at)}${at.who?.server_id && at.who.server_id !== at.api ? ` ROLL_AWS_SERVER_ID=${at.who.server_id}` : ""}\n${run(at, "./server")}` },
    ],
  },
  {
    id: "lambda",
    name: "AWS Lambda",
    mark: "cloud",
    group: "Servers",
    also: "function serverless extension layer amazon",
    steps: (at) => [
      { say: "Once in your AWS account", code: "aws iam enable-outbound-web-identity-federation\naws iam get-outbound-web-identity-federation-info" },
      { say: "Let the function in", sign: "lambda" },
      { say: "Add this to its role", code: `{\n  "Effect": "Allow",\n  "Action": "sts:GetWebIdentityToken",\n  "Resource": "*",\n  "Condition": {\n    "ForAnyValue:StringEquals": { "sts:IdentityTokenAudience": "${at.who?.audience ?? at.api}" },\n    "NumericLessThanEquals": { "sts:DurationSeconds": 300 }\n  }\n}` },
      { say: "Build the layer, with Go 1.24", code: `${clone}/sdk/lambda-extension && make\naws lambda publish-layer-version --layer-name roll-secrets-arm64 \\\n  --zip-file fileb://layer-arm64.zip --compatible-architectures arm64` },
      { say: "Attach it. This replaces all of the function's variables", code: `aws lambda update-function-configuration --function-name orders \\\n  --layers <the layer's ARN> \\\n  --environment 'Variables={ROLL_API_URL=${at.api},ROLL_IDENTITY=${id(at)},ROLL_ENV=${at.env},ROLL_PREFETCH=${at.env}:${at.path}}'` },
      { say: "Read one in the function", code: ask(at, "$AWS_SESSION_TOKEN") },
    ],
  },
  {
    id: "google",
    name: "Google Cloud",
    mark: "google",
    group: "Servers",
    also: "gcp gce compute engine vm",
    steps: (at) => [
      { say: "Its service account's number", code: "gcloud iam service-accounts describe web@acme.iam.gserviceaccount.com --format='value(uniqueId)'" },
      { say: "Let it in", sign: "google" },
      { say: "Start it with them", code: `export ROLL_API_URL=${at.api} ROLL_IDENTITY=${id(at)} ROLL_IDENTITY_KIND=gcp\n${run(at, "./server")}` },
    ],
  },
  {
    id: "azure-vm",
    name: "Azure",
    mark: "cloud",
    group: "Servers",
    also: "vm microsoft entra managed identity",
    steps: (at) => [
      { say: "Let its managed identity in", sign: "entra" },
      { say: "Start it with them", code: `export ROLL_API_URL=${at.api} ROLL_IDENTITY=${id(at)}\nexport ROLL_IDENTITY_KIND=azure ROLL_OIDC_AUDIENCE=${at.who?.audience ?? "api://roll-secrets"}\n${run(at, "./server")}` },
    ],
  },
  {
    id: "server",
    name: "Your own server",
    mark: "server",
    group: "Servers",
    also: "linux systemd bare metal vps hetzner ovh agent bootstrap machine",
    steps: (at) => [
      { say: "On the server", code: `${at.install.replace("| sh", "| ROLL_INSTALL_DIR=/usr/local/bin sh")}` },
      { say: "Let your servers in", sign: "machine" },
      { say: "As /etc/systemd/system/roll-secrets.service", code: unit(at) },
      { say: "Read one from your app", code: ask(at) },
    ],
  },
  {
    id: "windows",
    name: "Windows server",
    mark: "server",
    group: "Servers",
    also: "iis powershell service",
    steps: (at) => [
      { say: "As an administrator", code: `& ([scriptblock]::Create((${at.windows.replace(" | iex", "")}))) -System` },
      { say: "Make it a key", sign: "token" },
      { say: "Runs as a service. The last part is your app's account", code: `$env:ROLL_TOKEN = "…"\nroll --api ${at.api} secrets -p ${word(at.project)} -e ${at.env} agent --install-service --prefetch ${at.env}:${at.path} --token-reader "IIS AppPool\\shop"` },
      { say: "Read one from your app", code: `$token = Get-Content $env:ProgramData\\roll\\agent\\agent-token\nInvoke-RestMethod -Headers @{ "X-Roll-Token" = $token } "http://127.0.0.1:2773/secrets/${at.key}?env=${at.env}${at.path === "/" ? "" : "&path=" + at.path}"` },
    ],
  },
  {
    id: "terraform",
    name: "Terraform",
    mark: "terraform",
    group: "Servers",
    also: "opentofu hashicorp infrastructure",
    steps: (at) => [
      { say: "Make it a key", sign: "token" },
      { say: "Its settings", code: `export ROLL_API_URL=${at.api} ROLL_PROJECT=${word(at.project)}\nexport ROLL_TOKEN=…` },
      { say: "Read them, and leave none in the state", code: `ephemeral "roll_secrets_values" "${at.env.replaceAll("-", "_")}" {\n  environment = "${at.env}"${at.path === "/" ? "" : `\n  path        = "${at.path}"`}\n}`, source: { folder: "sdk/terraform-provider-roll", says: "Not in Terraform's registry yet" } },
    ],
  },
  {
    id: "ansible",
    name: "Ansible",
    mark: "code",
    group: "Servers",
    also: "playbook lookup",
    steps: (at) => [
      { say: "Install the collection", code: `${clone}\npip install ./sdk/python/roll_secrets\nansible-galaxy collection build sdk/ansible\nansible-galaxy collection install roll-secrets-*.tar.gz` },
      { say: "Make it a key", sign: "token" },
      { say: "Its settings", code: `export ROLL_API_URL=${at.api} ROLL_PROJECT=${word(at.project)}\nexport ROLL_TOKEN=…` },
      { say: "In a playbook", code: `value: "{{ lookup('roll.secrets.secret', '${at.key}', environment='${at.env}'${at.path === "/" ? "" : `, path='${at.path}'`}) }}"\nno_log: true` },
    ],
  },
  fromCode("Node.js", "node", "javascript typescript next express", (k) => `process.env.${k}`, "node server.js", (at) => `import { fromEnv } from "@roll/secrets";\n\nconst secrets = await fromEnv();\nconst { values } = await secrets.values("${at.env}"${at.path === "/" ? "" : `, { path: "${at.path}" }`});\nvalues.${at.key};`, "packages/secrets", "Not on npm yet"),
  fromCode("Python", "python", "django flask fastapi", (k) => `os.environ["${k}"]`, "python app.py", (at) => `import roll_secrets\n\nsecrets = roll_secrets.from_env()\nv = secrets.values("${at.env}"${at.path === "/" ? "" : `, path="${at.path}"`})\nv.values["${at.key}"]`, "sdk/python/roll_secrets", "Not on PyPI yet"),
  fromCode("Go", "go", "golang", (k) => `os.Getenv("${k}")`, "go run .", (at) => `c, err := secrets.FromEnv(ctx)\nv, err := c.Values(ctx, "${at.env}", "${at.path === "/" ? "" : at.path}")\nv.Values["${at.key}"]`, "sdk/go/secrets", "Not released yet"),
  fromCode("Java", "java", "kotlin spring jvm", (k) => `System.getenv("${k}")`, "java -jar app.jar", (at) => `RollSecrets c = RollSecrets.builder().build();\nValues v = c.values("${at.env}", "${at.path === "/" ? "" : at.path}");\nv.get("${at.key}");`, "sdk/java/secrets", "Not on Maven Central yet"),
  fromCode(".NET", "dotnet", "csharp c# asp", (k) => `Environment.GetEnvironmentVariable("${k}")`, "dotnet run", (at) => `using var c = new RollSecretsClient();\nvar v = await c.ValuesAsync("${at.env}"${at.path === "/" ? "" : `, new ValuesOptions { Path = "${at.path}" }`});\nvar value = v["${at.key}"];`, "sdk/dotnet/secrets", "Not on NuGet yet"),
  fromCode("Ruby", "ruby", "rails", (k) => `ENV["${k}"]`, "bin/rails server", (at) => `require "roll_secrets"\n\nc = RollSecrets.from_env\nv = c.values("${at.env}"${at.path === "/" ? "" : `, path: "${at.path}"`})\nv.values["${at.key}"]`, "sdk/ruby/roll_secrets", "Not on RubyGems yet"),
];

/** Only this computer gets there. */
const HERE = /^https?:\/\/(localhost|127\.|0\.0\.0\.0|\[::1?\])/;
/** What can't work yet: something elsewhere is told an address that only this computer has. */
export const outOfReach = (w: Way, api: string) => HERE.test(api) && (w.group === "CI" || w.group === "Servers") && !["terraform", "ansible"].includes(w.id);

/** What has to reach it, in a sentence. */
export const reacher = (w: Way) => (w.group === "CI" ? "the CI" : w.mark === "kubernetes" ? "the cluster" : w.id === "server" || w.id === "windows" ? "the server" : w.name);

/** To look at the steps themselves, not at what's in them. */
export const blank: At = { api: "", project: "", env: "", path: "/", key: "", install: "", windows: "" };
/** The way that explains one that's let in. */
export function wayOf(i: Identity): Way {
  const sign = signOf(i);
  return ways.find((w) => w.steps(blank).some((s) => s.sign === sign))!;
}
/** What it is: "GitHub Actions", or whose token it brings. */
export function sortOf(i: Identity) {
  const w = wayOf(i);
  return w.id === "oidc" ? i.issuer.replace(/^https:\/\//, "") : w.name;
}

export function find(query: string) {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  return ways.filter((w) => words.every((q) => `${w.name} ${w.also ?? ""} ${w.group}`.toLowerCase().includes(q)));
}
export const sourceOf = (folder: string) => `${SOURCE}/tree/main/${folder}`;
