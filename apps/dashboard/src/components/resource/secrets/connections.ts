import type { AtlasProject, AwsRole, AwsUser, CloudAccount, Directory, Finding, Gateway, GitHubApp, KubernetesCluster, OutsideDatabase, Rotator, SaasRotator, SnowflakeAccount, Sync } from "@/lib/secrets-api";
import { agoMs, untilMs } from "@/lib/time";
import type { Secret } from "./data";
import type { Field } from "./signs";
import type { Mark } from "./ways";
import { word } from "./ways";
import { listed, upper, when } from "./words";

export const groups = ["Databases", "Clouds and clusters", "Services", "Your network"] as const;

/** What a field becomes in the request; text where nothing's said. */
type As = "list" | "lines" | "number" | "map" | "yes" | "date";
/** A field of a connection. Its id is where it goes in the request: `target.app_id` is inside `target`; `_…` isn't sent. */
export type Asked = Field & {
  as?: As;
  /** Typed covered, never shown again. */
  secret?: boolean;
  options?: readonly (readonly [string, string])[];
  /** One of the project's own. */
  of?: "gateway" | "role";
};
/** The one thing it signs in with that ends or leaks: replaced in place, tried before it's kept. */
type Renew = { id: string; says: string; lines?: boolean; placeholder?: string };
export type Kind = {
  id: string;
  name: string;
  mark: Mark;
  group: (typeof groups)[number];
  also?: string;
  /** What roll does with it, in one line. */
  does: string;
  /** Its list at the server, and the kind of link that takes values from it. */
  at: Family;
  link?: string;
  asks: readonly Asked[];
  /** What every one of this kind has, unasked. */
  with?: Record<string, unknown>;
  /** At least one of these. */
  either?: readonly string[];
  /** What can be changed later. The rest is another connection. */
  edits?: readonly string[];
  renew?: Renew;
  /** What to run there before it can be added. */
  first?: (v: Values, at: { issuer: string; project: string }) => { says: string; run?: string; note?: string } | undefined;
};
export type Values = Record<string, string>;
export type Family = "aws-roles" | "aws-users" | "cloud-accounts" | "kubernetes" | "github-apps" | "snowflake-accounts" | "atlas-projects" | "outside-databases" | "directories" | "gateways" | "saas" | "rotators";
export type Known = {
  "aws-roles": AwsRole[];
  "aws-users": AwsUser[];
  "cloud-accounts": CloudAccount[];
  kubernetes: KubernetesCluster[];
  "github-apps": GitHubApp[];
  "snowflake-accounts": SnowflakeAccount[];
  "atlas-projects": AtlasProject[];
  "outside-databases": OutsideDatabase[];
  directories: Directory[];
  gateways: Gateway[];
  saas: SaasRotator[];
  rotators: Rotator[];
};
export const families: readonly Family[] = ["outside-databases", "atlas-projects", "snowflake-accounts", "directories", "gateways", "aws-roles", "aws-users", "cloud-accounts", "kubernetes", "github-apps", "saas", "rotators"];

const must = (ok: RegExp, say: string) => (v: string) => (ok.test(v) ? undefined : say);
const each = (ok: RegExp, say: string, split = /[\s,]+/) => (v: string) => (v.split(split).filter((x) => x.trim()).every((x) => ok.test(x.trim())) ? undefined : say);
const two = (say: string, ok = /^\S+$/, split = /[\s,]+/) => (v: string) => {
  const all = v.split(split).map((x) => x.trim()).filter(Boolean);
  return all.length === 2 && all[0].toLowerCase() !== all[1].toLowerCase() && all.every((x) => ok.test(x)) ? undefined : say;
};
const named = (placeholder: string): Asked => ({ id: "name", label: "Name", placeholder, wrong: must(/^[A-Za-z0-9_-]{1,64}$/, "Letters, digits, _ and -, 64 at most") });
const ca = (hint = "PEM. Only where its certificate isn't a public one"): Asked => ({ id: "ca", label: "Its certificate authority", placeholder: "-----BEGIN CERTIFICATE-----", hint, lines: true, free: true, more: true, wrong: must(/^-----BEGIN CERTIFICATE-----/, "Starts with -----BEGIN CERTIFICATE-----") });
const through: Asked = { id: "gateway", label: "Reached through", placeholder: "", of: "gateway", free: true };
const pem = (placeholder: string) => ({ placeholder, lines: true, secret: true, wrong: must(/^-----BEGIN [A-Z ]*PRIVATE KEY-----/, `Starts with ${placeholder}`) });

/** A server with logins: two that take turns, or one for each run. */
function database(id: string, name: string, mark: Mark, url: string, role: { label: string; placeholder: string; hint?: string }, more: Partial<Kind> = {}): Kind {
  const scheme = /^[^:]+/.exec(url)![0];
  const wrong = must(new RegExp(`^${scheme === "postgres" ? "postgres(ql)?" : scheme === "rediss" ? "rediss?" : scheme.startsWith("mongodb") ? "mongodb(\\+srv)?" : scheme}://\\S+@\\S+`), `Starts with ${scheme}:// and has the login in it`);
  return {
    id, name, mark, group: "Databases", at: "outside-databases", link: "outside_database",
    does: "roll replaces two logins in turn, or makes one for each run.",
    asks: [
      named("billing"),
      { id: "url", label: "Address, with a login", placeholder: url, hint: "A login of roll's own that may change the others", secret: true, wrong },
      through,
      { id: "roles", label: "Logins to replace", placeholder: "app_blue, app_green", hint: "Two that are there already. One keeps working while the other gets a new password", as: "list", free: true, wrong: two("Two different ones, with a comma between") },
      { id: "group", ...role, free: true },
      ca(),
    ],
    either: ["roles", "group"],
    edits: ["name", "url", "ca"],
    ...more,
  };
}
const role = (label = "Role for each run", hint = "A run gets a login of its own with this role's rights, gone when it ends") => ({ label, placeholder: "app_rw", hint });

/** Where the key roll signs in with is asked for, if not last. */
const KEY = "key";
/** A service that hands out keys: roll makes a new one, and ends the old one. */
function vendor(id: string, name: string, mark: Mark, credential: Omit<Asked, "id" | "secret"> | null, asks: (Asked | typeof KEY)[], more: Partial<Kind> = {}): Kind {
  const key = credential ? [{ ...credential, id: "credential", secret: true } as Asked] : [];
  const own = itsName(credential?.label ?? "").replace(/^its /, "the ");
  return {
    id, name, mark, group: "Services", at: "saas", link: "saas",
    does: "roll makes its keys, and replaces them on time.",
    asks: [
      named(id),
      ...asks.flatMap((a) => (a === KEY ? key : [{ ...a, id: a.id === "retire_original" ? a.id : `target.${a.id}` }])),
      ...(asks.includes(KEY) ? [] : key),
      ...(credential ? [{ id: "credential_expires_at", label: "It ends", placeholder: "", as: "date", hint: `When ${own} above ends. roll says so two weeks before`, free: true, more: true } as Asked] : []),
    ],
    with: { vendor: id },
    edits: ["name", ...(credential ? ["credential_expires_at"] : [])],
    ...(credential && { renew: { id: "credential", says: credential.label, placeholder: credential.placeholder } }),
    ...more,
  };
}
const text = (id: string, label: string, placeholder: string, more: Partial<Asked> = {}): Asked => ({ id, label, placeholder, ...more });
const days = (id: string, placeholder: string): Asked => text(id, "A key lasts", placeholder, { as: "number", free: true, more: true, hint: "In days", wrong: must(/^\d{1,3}$/, "A number of days") });
const hostname = must(/^[A-Za-z0-9.-]+\.[A-Za-z]{2,}$/, "Only the name, without https://");
const dn = /^[^\s=,][^\n\r]*=[^\n\r]+$/;

function directory(id: "openldap" | "active_directory", name: string, also: string): Kind {
  return {
    id, name, mark: id === "active_directory" ? "windows" : "people", group: "Your network", also, at: "directories", link: "directory",
    does: "roll replaces two accounts' passwords in turn, or makes a user for each run.",
    with: { flavor: id },
    asks: [
      named("corp"),
      text("url", "Address", "ldaps://dc1.example.com:636", { wrong: must(/^ldaps?:\/\/[^\s/?@]+\/?$/, "ldaps:// or ldap:// and the host, nothing after it") }),
      through,
      text("bind_dn", "Signs in as", "cn=roll,ou=svc,dc=example,dc=com", { wrong: must(dn, "Its whole name, like cn=roll,ou=svc,dc=example,dc=com") }),
      text("bind_password", "Its password", "Paste it", { secret: true }),
      text("managed_accounts", "Accounts to replace", "cn=app-blue,ou=svc,dc=example,dc=com\ncn=app-green,ou=svc,dc=example,dc=com", { as: "lines", lines: true, free: true, hint: "One on a line, two at most. With only one, the old password stops at once", wrong: (v) => (each(dn, "", /\n/)(v) !== undefined ? "Whole names, one on a line" : v.split("\n").filter((x) => x.trim()).length > 2 ? "Two at most" : undefined) }),
      text("user_base_dn", "Users for each run in", "ou=roll,dc=example,dc=com", { free: true, wrong: must(dn, "Its whole name, like ou=roll,dc=example,dc=com") }),
      text("groups", "They join", "cn=readers,ou=groups,dc=example,dc=com", { as: "lines", lines: true, free: true, more: true, hint: "Groups, one on a line", wrong: each(dn, "Whole names, one on a line", /\n/) }),
      ca(id === "active_directory" ? "PEM. Most domains have one of their own" : undefined),
    ],
    either: ["managed_accounts", "user_base_dn"],
    renew: { id: "bind_password", says: "Its password" },
  };
}

const subject = (project: string) => `roll-secrets:${project}`;
/** One provider for all of a project: its syncs sign in under names of their own. */
export const googleProvider = ({ issuer, project }: { issuer: string; project: string }) => `gcloud iam workload-identity-pools create roll --location=global
gcloud iam workload-identity-pools providers create-oidc roll --location=global \\
  --workload-identity-pool=roll --issuer-uri=${issuer} \\
  --attribute-mapping=google.subject=assertion.sub \\
  --attribute-condition="assertion.sub == '${subject(project)}' || assertion.sub.startsWith('${subject(project)}:')"`;

/** An AWS account's number and the role's own name, from its ARN. */
const arn = (v: string) => /^arn:aws[a-z-]*:iam::(\d{12}):role\/(?:.*\/)?([^/]+)$/.exec(v.trim());

export const kinds: readonly Kind[] = [
  database("postgres", "Postgres", "postgres", "postgres://roll:…@db.example.com:5432/shop", role(), { also: "postgresql rds supabase neon" }),
  database("mysql", "MySQL", "mysql", "mysql://roll:…@db.example.com:3306/shop", role(), { also: "mariadb planetscale rds" }),
  database("sqlserver", "SQL Server", "sqlserver", "sqlserver://roll:…@db.example.com:1433/shop", role("Database role for each run"), { also: "mssql microsoft azure sql" }),
  database("clickhouse", "ClickHouse", "clickhouse", "clickhouse://roll:…@db.example.com:8443/shop", role()),
  database("redis", "Redis", "redis", "rediss://roll:…@cache.example.com:6379", role("User to copy for each run", "A run gets a user of its own with this one's rules, gone when it ends"), { also: "valkey elasticache upstash" }),
  database("mongodb", "MongoDB", "mongodb", "mongodb+srv://roll:…@db.example.com", { ...role(), placeholder: "readWrite@shop" }, { also: "mongo" }),
  {
    id: "atlas", name: "MongoDB Atlas", mark: "mongodb", group: "Databases", also: "mongo", at: "atlas-projects", link: "mongodb_atlas",
    does: "roll replaces two database users in turn, or makes one for each run.",
    asks: [
      named("shop-atlas"),
      text("group_id", "Project id", "5f1d3c2b4a6e7f8091a2b3c4", { wrong: must(/^[0-9a-f]{24}$/i, "24 letters and digits") }),
      text("client_id", "Service account", "mdb_sa_id_…", { wrong: must(/^mdb_sa_id_\w+$/, "Starts with mdb_sa_id_") }),
      text("client_secret", "Its secret", "mdb_sa_sk_…", { secret: true }),
      text("managed_users", "Users to replace", "app_blue, app_green", { as: "list", free: true, hint: "Two that are there already. One keeps working while the other gets a new password", wrong: two("Two different ones, with a comma between") }),
      text("roles", "Roles for each run", "readWrite@shop, read@analytics", { as: "list", free: true, hint: "A run gets a user of its own with these, gone when it ends", wrong: each(/^[^\s@]+@[^\s@]+$/, "Like readWrite@shop, with a comma between") }),
    ],
    either: ["managed_users", "roles"],
    renew: { id: "client_secret", says: "Its secret", placeholder: "mdb_sa_sk_…" },
  },
  {
    id: "snowflake", name: "Snowflake", mark: "snowflake", group: "Databases", at: "snowflake-accounts", link: "snowflake",
    does: "roll replaces a user's key, or makes a user for each run.",
    asks: [
      named("warehouse"),
      text("account", "Account", "myorg-myaccount", { wrong: (v) => (/snowflakecomputing/i.test(v) ? "Without .snowflakecomputing.com" : /^[A-Za-z0-9_.-]+$/.test(v) ? undefined : "Letters, digits, -, _ and .") }),
      text("admin_user", "Signs in as", "ROLL_ADMIN", { wrong: must(/^[A-Za-z_][\w$]*$/, "Letters, digits, _ and $") }),
      { id: "admin_private_key", label: "Its private key", ...pem("-----BEGIN PRIVATE KEY-----") },
      text("managed_user", "User to replace", "SVC_APP", { free: true, hint: "Not the one roll signs in as", wrong: must(/^[A-Za-z_][\w$]*$/, "Letters, digits, _ and $") }),
      text("roles", "Roles for each run", "ANALYST, LOADER", { as: "list", free: true, hint: "A run gets a user of its own with these, gone when it ends", wrong: each(/^[A-Za-z_][\w$]*$/, "Letters, digits, _ and $, with a comma between") }),
      text("auth", "They sign in with", "", { options: [["key_pair", "A key"], ["password", "A password"]], start: "key_pair", free: true, more: true }),
      text("admin_role", "Works as the role", "ROLL_ADMIN", { free: true, more: true, hint: "Empty for the user's own" }),
      text("privatelink", "Through PrivateLink", "", { as: "yes", options: [["", "No"], ["yes", "Yes"]], free: true, more: true }),
    ],
    either: ["managed_user", "roles"],
    renew: { id: "admin_private_key", says: "Its private key", lines: true, placeholder: "-----BEGIN PRIVATE KEY-----" },
  },
  database("elasticsearch", "Elasticsearch", "elasticsearch", "elasticsearch://roll:…@search.example.com:9200", role(), { also: "elastic cloud" }),
  database("opensearch", "OpenSearch", "opensearch", "opensearch://roll:…@search.example.com:9200", role(), { also: "amazon" }),
  database("cassandra", "Cassandra, ScyllaDB", "cassandra", "cassandra://roll:…@db.example.com:9142/shop", role(), { also: "scylla cql" }),
  database("rabbitmq", "RabbitMQ", "rabbitmq", "rabbitmq://roll:…@mq.example.com:15671/shop", role("User to copy for each run", "A run gets a user of its own with this one's rights, gone when it ends"), { also: "queue amqp" }),

  {
    id: "aws", name: "AWS", mark: "aws", group: "Clouds and clusters", also: "amazon role sts", at: "aws-roles", link: "aws",
    does: "Keys that end by themselves, made for each run. No AWS key is kept here.",
    asks: [
      named("deploy"),
      text("role_arn", "Role", "arn:aws:iam::123456789012:role/roll-deploy", { hint: "Its ARN", wrong: (v) => (arn(v) ? undefined : "Like arn:aws:iam::123456789012:role/roll-deploy") }),
      text("trust", "It trusts", "", { options: [["oidc", "This roll"], ["external_id", "roll's AWS role"]], start: "oidc", free: true, more: true, hint: "With roll's AWS role it can also replace an IAM user's keys" }),
    ],
    edits: ["name", "role_arn", "trust"],
    first: (v, { issuer, project }) => {
      const [, account = "123456789012", name = "roll-deploy"] = arn(v.role_arn ?? "") ?? [];
      if (v.trust === "external_id") return { says: "The role has to trust roll's AWS role, with this condition", run: JSON.stringify({ StringEquals: { "sts:ExternalId": subject(project) } }, null, 2) };
      const host = issuer.replace(/^https?:\/\//, "");
      const policy = { Version: "2012-10-17", Statement: [{ Effect: "Allow", Principal: { Federated: `arn:aws:iam::${account}:oidc-provider/${host}` }, Action: "sts:AssumeRoleWithWebIdentity", Condition: { StringEquals: { [`${host}:aud`]: "sts.amazonaws.com", [`${host}:sub`]: subject(project) } } }] };
      return { says: "AWS has to trust it first. Run this there", run: `aws iam create-open-id-connect-provider --url ${issuer} --client-id-list sts.amazonaws.com\naws iam create-role --role-name ${word(name)} --assume-role-policy-document '${JSON.stringify(policy, null, 2)}'`, note: "Then give the role what it may do." };
    },
  },
  {
    id: "aws-user", name: "AWS IAM user", mark: "aws", group: "Clouds and clusters", also: "amazon access key", at: "aws-users", link: "aws_iam_user",
    does: "roll replaces the user's access key on time, for what can't use a role.",
    asks: [
      named("legacy-ci"),
      text("user", "User", "ci-deployer", { hint: "With one access key at most, so there's room for a new one", wrong: must(/^[\w+=,.@-]{1,64}$/, "Its name, not its ARN") }),
      text("role", "roll works as", "", { of: "role", hint: "It has to be allowed to list, make and delete this user's access keys" }),
    ],
    edits: ["name", "user", "role"],
  },
  {
    id: "gcp", name: "Google Cloud", mark: "google", group: "Clouds and clusters", also: "gcp", at: "cloud-accounts", link: "gcp",
    does: "Tokens that end by themselves, made for each run. No key is kept here.",
    with: { cloud: "gcp" },
    asks: [
      named("analytics"),
      text("service_account", "Service account", "reports@shop.iam.gserviceaccount.com", { wrong: must(/^\S+@\S+\.gserviceaccount\.com$/, "Ends with .gserviceaccount.com") }),
      text("audience", "Identity provider", "//iam.googleapis.com/projects/123/locations/global/workloadIdentityPools/roll/providers/roll", { wrong: must(/^\/\/iam\.googleapis\.com\/projects\/\S+\/providers\/\S+$/, "Starts with //iam.googleapis.com/projects/") }),
    ],
    first: (v, at) => {
      const account = v.service_account?.trim() || "reports@shop.iam.gserviceaccount.com";
      const pool = /projects\/.*(?=\/providers\/)/.exec(v.audience ?? "")?.[0] ?? "projects/123/locations/global/workloadIdentityPools/roll";
      return { says: "Google has to trust it first. Run this there", run: `${googleProvider(at)}\ngcloud iam service-accounts add-iam-policy-binding ${word(account)} \\\n  --role=roles/iam.workloadIdentityUser \\\n  --member=${word(`principal://iam.googleapis.com/${pool}/subject/${subject(at.project)}`)}`, note: "The first two only once for this project." };
    },
  },
  {
    id: "azure", name: "Azure", mark: "azure", group: "Clouds and clusters", also: "microsoft", at: "cloud-accounts", link: "azure",
    does: "Tokens that end by themselves, made for each run. No key is kept here.",
    with: { cloud: "azure" },
    asks: [
      named("infra"),
      text("tenant", "Tenant", "contoso.onmicrosoft.com"),
      text("client_id", "App registration", "00000000-0000-0000-0000-000000000000", { hint: "Its client id", wrong: must(/^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i, "Like 11111111-2222-3333-4444-555555555555") }),
      text("scope", "Token for", "https://management.azure.com/.default", { free: true, more: true, hint: "Empty for managing Azure" }),
    ],
    first: (v, { issuer, project }) => ({ says: "Azure has to trust it first. Run this there", run: `az ad app federated-credential create --id ${word(v.client_id?.trim() || "00000000-0000-0000-0000-000000000000")} --parameters '${JSON.stringify({ name: `roll-${project.replaceAll("_", "-")}`, issuer, subject: subject(project), audiences: ["api://AzureADTokenExchange"] }, null, 2)}'` }),
  },
  {
    id: "kubernetes", name: "Kubernetes", mark: "kubernetes", group: "Clouds and clusters", also: "eks gke aks cluster", at: "kubernetes", link: "kubernetes",
    does: "Tokens of a service account, made for each run.",
    asks: [
      named("prod-eu"),
      text("api_url", "API server", "https://ABC123.gr7.eu-west-1.eks.amazonaws.com", { wrong: must(/^https:\/\/[^\s/@?#]+(\/\S*)?$/, "Starts with https://") }),
      text("token", "Its token", "Paste it", { secret: true, hint: "Of a service account that may create tokens for others" }),
      { ...ca("PEM. Most clusters have one of their own"), id: "ca_pem", label: "The cluster's CA", more: false },
      text("namespaces", "Namespaces", "ci, staging, team-*", { as: "list", hint: "Secrets here may only ask for service accounts in these. * for all", wrong: each(/^(\*|[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?|[a-z0-9][-a-z0-9]{0,61}\*)$/, "Names, or a start with * after it, with a comma between") }),
      text("cluster_wide", "Rights in the whole cluster", "", { as: "yes", options: [["", "Never"], ["yes", "Allowed"]], free: true, more: true, hint: "Whether a secret may ask for a role of its own that isn't in one namespace" }),
    ],
    edits: ["namespaces", "cluster_wide"],
    renew: { id: "token", says: "Its token" },
  },

  {
    id: "github-app", name: "GitHub App", mark: "github", group: "Services", also: "token", at: "github-apps", link: "github_app",
    does: "GitHub tokens that end by themselves, made for each run.",
    asks: [
      named("deploy"),
      text("app_id", "App id", "123456", { as: "number", wrong: must(/^\d+$/, "Only digits") }),
      text("installation_id", "Installation id", "7890123", { as: "number", hint: "The number at the end of its address on GitHub", wrong: must(/^\d+$/, "Only digits") }),
      { id: "private_key", label: "Its private key", ...pem("-----BEGIN RSA PRIVATE KEY-----") },
      text("repositories", "Repositories", "web, api", { as: "list", hint: "A token never reaches more than these", wrong: each(/^[\w.-]{1,100}$/, "Their names without the owner, with a comma between") }),
      text("permissions", "Permissions", "contents:read, pull_requests:write", { as: "map", hint: "The most a token may do", wrong: each(/^[a-z_]{1,64}:(read|write|admin)$/, "Like contents:read, with a comma between", /,/) }),
      text("api_base", "Your own GitHub", "https://github.example.com/api/v3", { free: true, more: true, wrong: must(/^https:\/\/\S+$/, "Starts with https://") }),
    ],
    renew: { id: "private_key", says: "Its private key", lines: true, placeholder: "-----BEGIN RSA PRIVATE KEY-----" },
  },
  vendor("auth0", "Auth0", "auth0", { label: "Its secret", placeholder: "Paste it", hint: "It has to be allowed update:client_keys" }, [text("domain", "Domain", "acme.us.auth0.com", { wrong: hostname }), text("client_id", "Signs in as the app", "Its client id"), KEY, text("app_client_id", "App to replace the secret of", "Its client id", { hint: "The old secret stops at once: Auth0 keeps only one" })]),
  vendor("cloudflare", "Cloudflare", "cloudflare", { label: "API token", placeholder: "Paste it", hint: "One that may manage API tokens" }, [text("template", "Token to copy", "Its id", { hint: "New ones get the same rights as this one" }), text("account_id", "Account id", "023e105f4ecef8ad9ca31a8372d0c353", { free: true, more: true, hint: "Empty for your own user's tokens" })]),
  vendor("cognito", "Amazon Cognito", "aws", null, [text("region", "Region", "eu-west-1"), text("user_pool_id", "User pool", "eu-west-1_…"), text("client_id", "App client", "Its id", { hint: "roll replaces its secret" }), text("aws_role", "roll works as", "", { of: "role" }), { id: "retire_original", label: "The secret from before roll", placeholder: "", options: [["", "Stays"], ["yes", "Is deleted when it's in the way"]], as: "yes", free: true, more: true, hint: "Cognito keeps two. If it stays, replacing fails until somebody deletes one" }], { also: "aws", edits: ["name", "retire_original"] }),
  vendor("confluent", "Confluent Cloud", "confluent", { label: "Cloud API key", placeholder: "KEY:SECRET", wrong: must(/^\S+:\S+$/, "The key, a colon and its secret") }, [text("owner", "Keys of", "sa-…", { hint: "A service account or a user", wrong: must(/^(sa|u)-\w+$/, "Starts with sa- or u-") }), text("resource", "For the cluster", "lkc-…", { free: true, hint: "Empty for Cloud API keys" }), text("environment", "Its environment", "env-…", { free: true, more: true })], { also: "kafka" }),
  vendor("databricks", "Databricks", "databricks", { label: "Access token", placeholder: "Paste it", hint: "Of whoever the new ones are for" }, [text("host", "Workspace", "dbc-a1b2c3d4-e5f6.cloud.databricks.com", { wrong: hostname }), days("lifetime_days", "90")]),
  vendor("datadog", "Datadog", "datadog", { label: "API and application key", placeholder: "API key:application key", wrong: must(/^\S+:\S+$/, "Both, with a colon between") }, [text("key", "Keys to replace", "", { options: [["api", "API keys"], ["application", "Application keys"]], start: "api", free: true }), text("site", "Site", "datadoghq.com", { free: true, more: true }), text("scopes", "Scopes", "dashboards_read", { as: "list", free: true, more: true, hint: "Only for application keys. Empty for all the user may" })]),
  vendor("gitlab", "GitLab", "gitlab", { label: "Access token", placeholder: "Paste it", hint: "With the api scope, of a Maintainer or Owner" }, [text("project", "Project", "acme/web"), text("scopes", "Scopes of new ones", "read_api", { as: "list" }), text("access_level", "Role of new ones", "", { options: [["10", "Guest"], ["20", "Reporter"], ["30", "Developer"], ["40", "Maintainer"]], start: "40", as: "number", free: true, more: true }), text("host", "Your own GitLab", "gitlab.example.com", { free: true, more: true, wrong: hostname }), days("expires_days", "365")]),
  vendor("jenkins", "Jenkins", "jenkins", { label: "API token", placeholder: "Paste it", hint: "Of that same user" }, [text("host", "Controller", "ci.example.com", { wrong: hostname }), text("user", "User", "deploy-bot")]),
  vendor("entra", "Microsoft Entra", "entra", { label: "Its secret", placeholder: "Paste it", hint: "This app has to own the other one, or manage all" }, [text("tenant", "Tenant", "contoso.onmicrosoft.com"), text("client_id", "Signs in as the app", "Its client id"), KEY, text("object_id", "App to replace the secret of", "Its object id")], { also: "azure ad" }),
  vendor("okta", "Okta", "okta", { label: "API token", placeholder: "Paste it", hint: "One that may manage the app" }, [text("domain", "Domain", "acme.okta.com", { wrong: hostname }), text("app_id", "App", "0oa…", { hint: "roll replaces its client secret" })]),
  vendor("openai", "OpenAI", "openai", { label: "Admin key", placeholder: "Paste it" }, [text("project_id", "Project", "proj_…", { wrong: must(/^proj_\w+$/, "Starts with proj_") })]),
  vendor("paddle", "Paddle", "paddle", { label: "API key", placeholder: "Paste it", hint: "roll makes the next one with it" }, [text("api_key_id", "Id of the key", "apikey_…", { wrong: must(/^apikey_\w+$/, "Starts with apikey_") }), days("expires_days", "90")]),
  vendor("prismacloud", "Prisma Cloud", "prismacloud", { label: "Access key", placeholder: "ACCESS_KEY_ID:SECRET", hint: "Of a System Admin", wrong: must(/^\S+:\S+$/, "The id, a colon and its secret") }, [text("api", "API", "api.prismacloud.io", { wrong: hostname }), text("service_account", "Service account", "deploy-bot"), text("prisma_id", "Prisma id", "123456789", { free: true, more: true }), days("expires_days", "90")], { also: "palo alto" }),
  vendor("salesforce", "Salesforce", "salesforce", { label: "Consumer key and secret", placeholder: "KEY:SECRET", hint: "roll signs in with these. Of another external client app", wrong: must(/^\S+:\S+$/, "The key, a colon and the secret") }, [text("domain", "My Domain", "acme.my.salesforce.com", { wrong: hostname }), text("app_id", "External client app", "0xI…", { hint: "roll replaces its secret" }), text("consumer_id", "Its OAuth consumer", "888…")]),
  vendor("sendgrid", "SendGrid", "sendgrid", { label: "API key", placeholder: "Paste it", hint: "One that may manage API keys" }, [text("scopes", "Scopes of new ones", "mail.send", { as: "list", free: true, hint: "Empty for everything" })], { also: "mail" }),
  vendor("sonarqube", "SonarQube", "sonarqube", { label: "User token", placeholder: "Paste it", hint: "Of whoever the new ones are for" }, [text("kind", "Tokens to replace", "", { options: [["user", "A user's"], ["global_analysis", "Analysis, all projects"], ["project_analysis", "Analysis, one project"]], start: "user", free: true }), text("project", "Project key", "my-project", { free: true, hint: "Only for the analysis of one project" }), text("host", "Your own server", "sonar.example.com", { free: true, hint: "Empty for SonarQube Cloud, which only has a user's tokens", wrong: hostname }), days("expires_days", "90")]),
  vendor("twilio", "Twilio", "twilio", { label: "Auth token", placeholder: "Paste it", hint: "Or a main API key as SK…:secret" }, [text("account_sid", "Account", "AC…", { wrong: must(/^AC\w+$/, "Starts with AC") })], { also: "sms" }),
  {
    id: "endpoint", name: "Your own endpoint", mark: "webhook", group: "Services", also: "webhook rotator url", at: "rotators", link: "rotator",
    does: "roll asks it for a new value on time, and says when the old one can go.",
    asks: [
      named("stripe"),
      text("url", "URL", "https://rotate.example.com/stripe", { wrong: must(/^https:\/\/[^\s/]+/, "Starts with https://") }),
      text("test", "Before a new one is used", "", { as: "yes", options: [["", "Nothing"], ["yes", "Ask it whether it works"]], free: true, hint: "If it says no, the old value stays" }),
    ],
    edits: ["name", "url", "test"],
  },

  {
    id: "gateway", name: "Gateway", mark: "server", group: "Your network", also: "private vpc tunnel firewall", at: "gateways",
    does: "A small program inside your network. roll reaches databases there through it.",
    asks: [
      named("vpc-prod"),
      text("_allow", "It may reach", "10.0.0.0/8:5432", { hint: "Kept in the line you start it with, so only you can widen it", start: "10.0.0.0/8:5432", wrong: each(/^\S+:(\d+(-\d+)?|\*)$/, "An address and a port, with a comma between") }),
      text("token", "Signs in with", "", { as: "yes", options: [["yes", "A key"], ["", "An identity of its own"]], start: "yes", free: true, more: true, hint: "An identity is for a cluster or a machine that has one. Let it in under Machines and CI" }),
    ],
  },
  directory("openldap", "OpenLDAP", "ldap directory"),
  directory("active_directory", "Active Directory", "ldap directory windows microsoft ad"),
];

export const kindOf = (id: string) => kinds.find((k) => k.id === id);
export const findKind = (k: Kind, query: string) => {
  const text = `${k.name} ${k.also ?? ""} ${k.group}`.toLowerCase();
  return query.toLowerCase().split(/\s+/).every((q) => text.includes(q));
};

/** What's asked again to change one that's there: only what the server changes in place. */
export const asksOf = (k: Kind, editing: boolean) => (editing ? k.asks.filter((a) => k.edits?.includes(a.id)).map((a) => (a.secret || a.id === "ca" || (k.id === "endpoint" && a.id === "url") ? { ...a, free: true, more: false, hint: "Empty to keep the one it has" } : { ...a, more: false })) : k.asks);
export const wrong = (a: Asked, v: string) => (v.trim() ? a.wrong?.(v.trim()) : a.free ? undefined : "Has to be filled in");
/** Two ways, of which one is enough. */
export const neither = (k: Kind, v: Values) => !!k.either && k.either.every((id) => !v[id]?.trim());

/** What the form asks for, as the server takes it. What's empty stays out, unless it's a change. */
export function bodyOf(k: Kind, v: Values, asks: readonly Asked[], editing = false) {
  const out: Record<string, unknown> = editing ? {} : { ...k.with };
  for (const a of asks) {
    if (a.id.startsWith("_")) continue;
    const typed = v[a.id]?.trim() ?? "";
    const is = valueOf(a, typed);
    if (is === undefined && !(editing && a.as === "date")) continue;
    const [at, inside] = a.id.split(".");
    if (inside) out[at] = { ...(out[at] as object), [inside]: is };
    else out[at] = is ?? null;
  }
  // The server wants the list, also when it's empty.
  if (!editing && k.at === "outside-databases") out.roles ??= [];
  if (!editing && k.at === "saas") out.target ??= {};
  return out;
}
function valueOf(a: Asked, v: string): unknown {
  if (a.as === "yes") return v === "yes";
  if (!v) return undefined;
  switch (a.as) {
    case "list":
      return v.split(/[\s,]+/).filter(Boolean);
    case "lines":
      return v.split("\n").map((x) => x.trim()).filter(Boolean);
    case "number":
      return Number(v);
    case "map":
      return Object.fromEntries(v.split(",").filter((x) => x.trim()).map((x) => x.split(":").map((y) => y.trim())));
    case "date":
      return Date.parse(`${v}T00:00:00Z`);
    default:
      return v;
  }
}

/** One that's there, whatever it is. */
export type Connection = { id: string; name: string; kind: Kind; by: string; at: number; /** Where it is, as its owner would say it. */ to: string; raw: Record<string, unknown>; gateway?: string };
// A database's answer has its host only, not what it is.
const unknown: Kind = { ...kindOf("postgres")!, id: "database", name: "Database", mark: "database", asks: kindOf("postgres")!.asks.map((a) => (a.id === "url" ? { ...a, placeholder: "postgres://roll:…@db.example.com:5432/shop", wrong: must(/^[a-z+]+:\/\/\S+@\S+/, "The whole address, with the login in it") } : a)) };
export function connections(all: Partial<Known>): Connection[] {
  const of = <F extends Family>(at: F, kind: (x: Known[F][number]) => Kind | undefined, to: (x: Known[F][number]) => string): Connection[] =>
    (all[at] ?? []).flatMap((x) => {
      const k = kind(x);
      return k ? [{ id: x.id, name: x.name, kind: k, by: x.created_by, at: x.created_at, to: to(x), raw: x as unknown as Record<string, unknown>, ...("gateway" in x && x.gateway && { gateway: x.gateway as string }) }] : [];
    });
  const target = (x: SaasRotator) => {
    const t = x.target as Record<string, unknown>;
    return String(t.domain ?? t.host ?? t.project ?? t.project_id ?? t.account_sid ?? t.owner ?? t.user_pool_id ?? t.tenant ?? t.api ?? t.site ?? t.account_id ?? "");
  };
  return [
    ...of("outside-databases", () => unknown, (x) => x.host),
    ...of("atlas-projects", () => kindOf("atlas"), (x) => x.group_id),
    ...of("snowflake-accounts", () => kindOf("snowflake"), (x) => x.account),
    ...of("directories", (x) => kindOf(x.flavor), (x) => x.url.replace(/^ldaps?:\/\//, "")),
    ...of("gateways", () => kindOf("gateway"), (x) => x.status.allow.join(", ")),
    ...of("aws-roles", () => kindOf("aws"), (x) => x.role_arn.replace(/^arn:aws[a-z-]*:iam::(\d+):role\//, "$1, ")),
    ...of("aws-users", () => kindOf("aws-user"), (x) => x.user),
    ...of("cloud-accounts", (x) => kindOf(x.cloud), (x) => (x.cloud === "gcp" ? x.service_account : x.tenant)),
    ...of("kubernetes", () => kindOf("kubernetes"), (x) => x.api_url.replace(/^https:\/\//, "")),
    ...of("github-apps", () => kindOf("github-app"), (x) => listed(x.repositories)),
    ...of("saas", (x) => kindOf(x.vendor), target),
    ...of("rotators", (x) => ({ ...kindOf("endpoint")!, ...(/^stripe(?![a-z])/i.test(x.name) && { mark: "stripe" as const }) }), (x) => x.host),
  ];
}

export type Uses = { secrets: { id: string; key: string; path: string; envs: string[] }[]; /** Other connections, and syncs, by name. */ others: { id: string; name: string; place: "connections" | "syncs" }[] };
/** What stops working without it. A name in a folder this person can't look into isn't in it; the server knows those. */
export function usesOf(c: Connection, all: readonly Connection[], secrets: readonly Secret[], syncs: readonly Sync[], to: (s: Sync) => string): Uses {
  const mine = secrets.flatMap((s) => {
    const envs = Object.entries(s.cells).flatMap(([env, x]) => (x?.source === "own" && x.link?.kind === c.kind.link && x.link?.ref === c.id ? [env] : []));
    return envs.length ? [{ id: s.id, key: s.key, path: s.path, envs }] : [];
  });
  const others = [
    ...all.filter((x) => x.gateway === c.id || (c.kind.id === "aws" && (x.raw.role === c.id || (x.raw.target as { aws_role?: string } | undefined)?.aws_role === c.id))).map((x) => ({ id: x.id, name: x.name, place: "connections" as const })),
    ...(c.kind.id === "aws" ? syncs.filter((s) => s.target?.role === c.name).map((s) => ({ id: s.id, name: to(s), place: "syncs" as const })) : []),
  ];
  return { secrets: mine, others };
}

const SOON = 14 * 86_400_000;
export type Standing = { says?: string; bad?: boolean; small?: string; fix?: "gateway" | "renew" | "namespaces" };
/** What's wrong with it, or soon will be. */
export function standing(c: Connection, all: readonly Connection[], now = Date.now()): Standing {
  const through = c.gateway && all.find((x) => x.id === c.gateway);
  if (through && !live(through)) return { says: `can't be reached, ${through.name} is offline`, bad: true, fix: "gateway" };
  if (c.kind.id === "gateway" && !live(c)) {
    const seen = (c.raw as unknown as Gateway).status.last_seen_at;
    return seen ? { says: `is offline since ${agoMs(seen, now)}`, bad: true } : { says: "hasn't started yet" };
  }
  if (c.kind.id === "kubernetes" && c.raw.namespaces === null) return { says: "reaches every namespace", fix: "namespaces" };
  const ends = c.raw.credential_expires_at as number | undefined;
  if (ends && ends <= now) return { says: `${itsName(c.kind.renew!.says)} has ended`, bad: true, fix: "renew" };
  if (ends && ends - now < SOON) return { small: `${c.kind.renew!.says} ends ${untilMs(ends, now)}`, fix: "renew" };
  return {};
}
/** What Health found about a source: its key is the name, and it's in no environment. */
export function foundInSource(f: Finding): string | undefined {
  if (f.environment) return undefined;
  if (f.issue === "kubernetes_unscoped") return "Whoever may add a secret here can ask for any service account in the cluster";
  const kind = kindOf(/^its (\S+) credential/.exec(f.detail)?.[1] ?? "");
  if (!kind?.renew) return undefined;
  const its = upper(itsName(kind.renew.says)), day = /\d{4}-\d\d-\d\d/.exec(f.detail)?.[0];
  return f.issue === "expired" ? `${its} for ${kind.name} has ended, so roll can't replace its keys` : f.issue === "expiring" ? `${its} for ${kind.name} ends${day ? ` ${when(Date.parse(`${day}T12:00:00`))}` : " soon"}` : undefined;
}
/** "its admin key", in a sentence. */
export function itsName(s: string) {
  return `its ${/^(API|OAuth)/.test(s) ? s : s.replace(/^Its /, "").replace(/^./, (x) => x.toLowerCase())}`;
}
export const live = (c: Connection) => !!(c.raw as unknown as Gateway).status?.online;
