# The roll Terraform provider

roll secrets as code (docs/secrets.md, "Terraform"): a project's environments, its keys (a value,
or a link to a roll resource on the project's canvas) and, as a data source, an environment's
values for another provider's configuration. Also roll apps' services (docs/apps/README.md,
"Terraform"), roll previews' rules, bypass secret and deploy hooks (docs/previews.md, "Surfaces"),
roll search's clusters, API keys and snapshot repositories
(docs/search/README.md, "Terraform"), and access as code (docs/permissions.md, "Testing access as
code"): tokens, machine clients, roll's token policy, the MCP gateway's upstreams, and a data
source that asks roll's evaluator for a decision so a plan can assert it.

## Install

The provider isn't published yet. Build it from this repository, with Go 1.25 or later, into the
folder where Terraform looks for local providers (on macOS and Linux):

```sh
git clone --depth 1 https://github.com/roll-sh/roll
cd roll/sdk/terraform-provider-roll
go build -o ~/.terraform.d/plugins/registry.terraform.io/roll-sh/roll/0.1.0/$(go env GOOS)_$(go env GOARCH)/terraform-provider-roll_v0.1.0 .
```

## Use

```hcl
terraform {
  required_providers {
    roll = {
      source  = "roll-sh/roll"
      version = "0.1.0"
    }
  }
}

provider "roll" {
  # Or ROLL_API_URL, ROLL_TOKEN and ROLL_PROJECT, as the CLI reads them.
  api_url = "https://api.roll.example"
  project = "prj_…"
  # insecure_http = true  # (or ROLL_INSECURE_HTTP=1) for a plain http:// API that isn't loopback,
  #                       # such as an in-cluster rolld: the token then crosses that network in the clear.
}

resource "roll_secrets_environment" "production" {
  slug      = "production"
  protected = true
  approvals = 1                 # left out: roll's (1 when protected) or the dashboard's
  approvers = ["role:owner"]    # left out: whoever the dashboard named
}

# Changes to /payments in staging (and every folder under it) need an approval.
resource "roll_secrets_folder_policy" "payments" {
  environment = "staging"
  path        = "/payments"
  approvals   = 1
}

resource "roll_secret" "stripe" {
  environment = roll_secrets_environment.production.slug
  key         = "STRIPE_KEY"
  value       = var.stripe_key
}

resource "roll_secret" "db" {
  environment = "staging"
  key         = "DATABASE_URL"
  link = { kind = "postgres", ref = "ep_…", field = "url", mode = "dynamic" }
}

# CI logs in with its own OIDC token: no stored token (needs the operator's or a person's token).
resource "roll_secrets_identity" "ci" {
  name         = "ci"
  issuer       = "https://token.actions.githubusercontent.com"
  audience     = "https://api.roll.example"
  subject      = "repo:acme/web:ref:refs/heads/main"
  environments = ["staging"]
  actions      = ["read", "reveal"]
}

# A token for a service: a roll token with one rule on the project (revoked on destroy).
resource "roll_secrets_token" "web" {
  name         = "web"
  environments = ["production"]
  actions      = ["read", "reveal"]
  expires_at   = "2027-01-01T00:00:00Z"
}

resource "roll_secrets_sync" "vercel" {
  environment = "production"
  kind        = "vercel"
  target      = { project = "web", target = "production", token_key = "VERCEL_TOKEN" }
}

# An organization's GitHub Actions secrets for two of its repos, named PRODUCTION__<key>.
resource "roll_secrets_sync" "github_org" {
  environment = "production"
  kind        = "github"
  target      = { org = "acme", repos = "web,api" }
  template    = "{{ENVIRONMENT}}__{{key}}"
}

# Into the state: never a dynamic credential (left out, named in dynamic_keys).
data "roll_secrets_values" "production" {
  environment = "production"
}

# Without values in the state (Terraform 1.11+): read for this run only, write write-only.
ephemeral "roll_secrets_values" "production" {
  environment = "production"
  dynamic     = true # a dynamic credential for the run, revoked when it closes
}

resource "roll_secret" "staging_db" {
  environment      = "staging"
  key              = "DB_URL"
  value_wo         = ephemeral.roll_secrets_values.production.values["DB_URL"]
  value_wo_version = 1 # bump to write it again
}

# What a project registers itself: credentials go in write-only (Terraform 1.11+), from ephemeral
# variables or resources, so they reach neither the plan nor the state.
resource "roll_secrets_rotator" "vendor" {
  name          = "vendor"
  url           = "https://rotate.example/roll"   # .secret: its signing secret, shown once
  rotate_secret = { round = "1" }                 # change it to rotate the signing secret
  test          = true                            # it tests each value it issues before roll serves it
  # A URL with a token in it goes in write-only instead of url:
  #   url_wo         = "https://rotate.example/roll?token=${var.hook_token}"
  #   url_wo_version = 1                            # bump it to send a new one (in place)
}

resource "roll_secrets_audit_sink" "splunk" {
  url              = "https://splunk.example/services/collector"   # or bucket:…, search:…, stream:…
  format           = "splunk"                                      # roll (signed), datadog, bearer
  token_wo         = var.hec_token
  token_wo_version = 1
}

resource "roll_secrets_github_app" "deploy" {
  name                   = "deploy"
  app_id                 = 123
  installation_id        = 456
  private_key_wo         = var.github_app_key
  private_key_wo_version = 1
  repositories           = ["web"]
  permissions            = { contents = "write", pull_requests = "write" }
}

resource "roll_secrets_aws_role" "deploy" {
  name     = "deploy"
  role_arn = "arn:aws:iam::123456789012:role/roll"
  trust    = "oidc"                  # or external_id (the default)
}

resource "roll_secrets_aws_user" "legacy" {
  name = "legacy"
  role = roll_secrets_aws_role.deploy.id   # an external_id role
  user = "legacy-ci"
}

# A vendor's own keys, issued and revoked by roll with a credential it keeps sealed.
resource "roll_secrets_saas_rotator" "gitlab" {
  name                  = "gitlab"
  vendor                = "gitlab"
  target                = jsonencode({ project = "acme/web", scopes = ["read_api"], expires_days = 90 })
  credential_wo         = var.gitlab_admin_token   # an ephemeral variable: never in the state
  credential_wo_version = 1                        # bump it to replace the credential in place
  credential_expires_at = "2027-03-31T00:00:00Z"   # health warns two weeks before
}

resource "roll_secrets_cloud_account" "gcp" {
  name            = "gcp"
  cloud           = "gcp"            # or azure: tenant, client_id, scope
  audience        = "//iam.googleapis.com/projects/1/locations/global/workloadIdentityPools/roll/providers/roll"
  service_account = "deploy@acme.iam.gserviceaccount.com"
}

# The project's whole list: one per project.
resource "roll_secrets_required_keys" "all" {
  keys = [
    { key = "DATABASE_URL" },
    { key = "PORT", path = "/api", type = "port", owner = "@payments" },
  ]
}

resource "roll_secrets_kms_key" "cmk" {
  key = "arn:aws:kms:eu-west-1:123456789012:key/…"
}

# The project's own settings; one left out keeps roll's.
resource "roll_secrets_project" "shop" {
  leak_rotate     = "managed"   # a leaked managed key rotates at once ("When a value leaks")
  history_days    = 365         # 0 keeps old values forever
  validity_checks = "on"
}

# roll apps: a whole service (its run and build settings), a cron service, a variable, a custom
# domain, environments and their settings, a link, a log drain and a notification target
# (docs/apps/http-api.md).
resource "roll_app_service" "web" {
  name          = "web"
  git_url       = "https://github.com/acme/web"   # or image, or repo (roll code); none: roll up
  # git_username = "deploy"; git_token = var.gitlab_token   # a private repository's login
  max_instances = 3

  # Any other run setting, as the API's `Run` names it. Only these keys are Terraform's.
  run = jsonencode({
    cpu            = 1
    health_path    = "/healthz"
    health_every_s = 15
    pre_deploy     = "bin/migrate"
    volume         = { mount = "/data", size_gb = 10 }
    schedules      = [{ name = "sweep", schedule = "0 * * * *", command = "bin/sweep" }]
  })
  build = jsonencode({ watch = ["web/**"], timeout_s = 900 })   # the API's `Build`
}

resource "roll_app_service" "nightly" {
  name     = "nightly"
  image    = "ghcr.io/acme/jobs:1"                 # private: its login comes with it
  registry_wo = { username = "acme-bot", password = var.ghcr_token }   # write-only; kind = "ecr" too
  type     = "cron"
  schedule = "0 3 * * *"                           # or in run, with its timezone and retries
  run      = jsonencode({ timezone = "Europe/Budapest", retries = 2 })
}

resource "roll_app_variable" "level" {
  service = roll_app_service.web.id
  name    = "LOG_LEVEL"
  value   = "info"
}

resource "roll_app_domain" "www" {
  service  = roll_app_service.web.id
  hostname = "www.example.com"   # point its CNAME at .target
}

resource "roll_app_environment" "staging" {
  service = roll_app_service.web.id
  name    = "staging"
  branch  = "develop"            # none: it deploys only when asked
  # Any other setting its PUT takes (the API's `EnvironmentPut`): sent when it changes.
  settings = jsonencode({ run = { max_instances = 1 }, rate_limit = { per_minute = 600 } })
  # A password for its visitors: write-only (Terraform 1.11+), never in the plan or the state.
  access_password_wo         = var.staging_password
  access_password_wo_version = 1   # bump it to send a new one
}

# Production comes with the service: naming it here sets its settings.
resource "roll_app_environment" "production" {
  service  = roll_app_service.web.id
  name     = "production"
  settings = jsonencode({ allow_ips = ["203.0.113.0/24"], log_retention_days = 30 })
}

# Where the project's logs go. Its headers are write-only (Terraform 1.11+): sealed by roll,
# never read back, never in the plan or the state.
resource "roll_app_log_drain" "datadog" {
  url                = "https://http-intake.logs.datadoghq.com/api/v2/logs"
  headers_wo         = { "dd-api-key" = var.datadog_key }
  headers_wo_version = 1          # bump it to send them again
  sources            = ["runtime", "http"]   # also build, audit, traces, metrics
  # A URL that carries a token: url_wo = var.drain_url, url_wo_version = 1, instead of url.
  # Or bucket = "logs" (roll storage), or search = "sc_…" (roll search: logs, and each minute's
  # metrics unless metrics = false).
}

resource "roll_app_link" "orders" {
  service = roll_app_service.web.id
  kind    = "postgres"           # redis, bucket, stream, nosql, search, service
  ref     = "orders"
  prefix  = "ORDERS"             # ORDERS_DATABASE_URL; .vars names them
}

resource "roll_app_notification" "failures" {
  kind   = "slack"
  url    = var.slack_webhook
  events = ["deploy.failed", "crash_loop"]
}

# The project's public status page: what it shows (incidents are posted as they happen).
resource "roll_app_status_page" "status" {
  title = "Acme status"
  items = [{ service = roll_app_service.web.id, check = "home" }]   # none: every check and heartbeat
}

# A private registry's login for an image service. The password is write-only (Terraform 1.11+).
resource "roll_app_registry_login" "ghcr" {
  service             = roll_app_service.nightly.id
  username            = "acme-bot"
  password_wo         = var.ghcr_token
  password_wo_version = 1          # bump it to send a new one
  # kind = "ecr": username is the access key's id, password_wo its secret access key.
}

# A URL that deploys production when POSTed to (CI, a registry's webhook): .url, sensitive.
resource "roll_app_deploy_hook" "ci" {
  service  = roll_app_service.web.id
  rotation = 1                     # change it for a new URL; the old one stops working
}

# roll previews (docs/previews.md, "Surfaces"): a project's rules, reviewed as code. An attribute
# left out keeps roll's; destroying it turns previews off.
resource "roll_preview_settings" "rules" {
  enabled       = true
  access        = "team"                  # link, team or public
  egress        = "roll"                  # only roll's products, and:
  egress_hosts  = ["api.stripe.com"]
  ttl_hours     = 72
  max_usd_month = 200
  mail          = "catch"
  masking = {
    "postgres:orders" = { "public.users.email" = "email", "public.users.phone" = "redact" }
  }
  env = { LOG_LEVEL = "debug", STRIPE_KEY = "roll://staging/STRIPE_KEY" }   # sensitive
  # Any other rule the API's Settings has; objects merge into roll's.
  settings = jsonencode({
    checks  = { screenshot = true, pages = ["/", "/pricing"] }   # github.screenshot… before 2026-12
    secrets = { base = "staging" }
    release = { image = "node:22", run = "npm run migrate" }
    # CI opens private previews with its own OIDC token (x-roll-preview-oidc), no secret kept:
    # GitHub's issuer with no subject is the preview's own repo's jobs.
    bypass_issuers = [{ issuer = "https://token.actions.githubusercontent.com" }]
  })
  # Sign-ins (sensitive): roll seals a typed value that isn't a $NAME and answers it as ***; the
  # state keeps what was written.
  checks_login = jsonencode({ page = "/login", steps = [{ type = ["#email", "$QA_USER"] }, { type = ["#password", "$QA_PASSWORD"] }, { click = "button[type=submit]" }] })
  replay_login = jsonencode({ path = "/api/login", body = { email = "$QA_USER", password = "$QA_PASSWORD" } })
}

# CI's bypass secret (x-roll-preview-bypass): .secret, sensitive, from the one answer that has it,
# so it's in the state. CI with an OIDC token needs none (bypass_issuers above).
resource "roll_preview_bypass" "ci" {
  rotation = 1                     # change it for a new secret; the old one stops working
}

# A secret URL a CMS's publish webhook POSTs to, rebuilding the matching branches' previews: .url.
resource "roll_preview_deploy_hook" "cms" {
  name     = "contentful"
  branches = ["main", "release/*"]
}

data "roll_app_service" "api" {
  name = "api"                   # made elsewhere: .url, .environments
}

# A machine client (docs/permissions.md, "Machine clients"): GitHub Actions on acme/web's main
# branch trades the job's own OIDC token at .token_endpoint (client id .client_id) for an hour's
# token that may deploy apps. Needs the operator's token (ROLL_TOKEN), not a scoped one.
resource "roll_machine_client" "web_ci" {
  name = "web-ci"

  rule {
    product   = "apps"
    resources = "*"                # or one resource block per resource, below
    actions   = { read = "allow", deploy = "allow" }
  }
  # Uploading code to production, running a job there or setting its variables runs code with
  # production's values, so it needs reveal there as well as deploy (docs/apps/README.md,
  # "Permissions and MCP").
  rule {
    product      = "apps"
    resources    = "*"
    environments = ["production"]
    actions      = { reveal = "allow" }
  }
  rule {
    product = "secrets"
    resource { project = "prj_…" } # or resource { id = "…" index = "…" }
    environments = ["production"]
    actions      = { read = "allow", reveal = "ask" }   # ask: a person approves each use
  }

  oidc {
    issuer  = "https://token.actions.githubusercontent.com"
    subject = "repo:acme/web:ref:refs/heads/main"
    claims  = { repository_owner_id = "1234" }
    # audience: roll's API URL when left out
  }
  # or, instead of oidc, a key it signs with: public_jwk = jsonencode({ kty = "OKP", crv = "Ed25519", x = "…" })
}

# Access as code (docs/permissions.md, "Testing access as code"): a token with any rules, tested
# by roll's own evaluator before it's made. A plan whose rules would let the agent delete a
# database without asking fails here, and nothing is applied.
locals {
  agent_rules = jsonencode([
    { product = "postgres", resources = [{ project = "prj_…" }], actions = { read = "allow", write = "allow", delete = "ask" } },
  ])
}

data "roll_access_check" "agent_delete" {
  method = "DELETE"
  path   = "/v1/projects/prj_…"
  rules  = local.agent_rules       # or token = "tok_…" for one that exists; neither: the provider's own
  lifecycle {
    postcondition {
      condition     = self.decision != "allow"
      error_message = "the agent's token must ask before it deletes a database"
    }
  }
}

resource "roll_token" "agent" {
  name       = "agent"
  rules      = local.agent_rules
  expires_at = "2027-06-01T00:00:00Z"
  depends_on = [data.roll_access_check.agent_delete]
  # .token is the secret (rlt_…), sensitive, set once when it's made
}

# What a change would do to the last week's requests (docs/permissions.md, "What would change"),
# replayed through roll's evaluator before it's applied (an admin's): a new guardrail that would
# refuse requests that went through fails the plan. token + rules asks the same of a token's change.
data "roll_access_simulation" "guardrails" {
  policy = jsonencode({ never = [{ product = "postgres", resources = [{ project = "prj_live" }], actions = ["delete"] }] })
  lifecycle {
    postcondition {
      condition     = self.lost == 0
      error_message = "the guardrail would refuse ${self.lost} recent requests: ${self.rows}"
    }
  }
}

# roll's rules for every token: the operator's, one per server.
resource "roll_access_policy" "tokens" {
  max_days       = 90
  require_expiry = true
  approve_people = ["reveal", "admin"]
  approval_rules = jsonencode([{ product = "secrets", actions = ["reveal"], environments = ["production"], approvals = 2 }])
  mcp_lockdown   = true
  reviews_every_days = 90   # sponsors confirm the grants they sponsor every 90 days
}

# Another MCP server behind roll's gateway (docs/mcp.md). Its credential is write-only.
resource "roll_mcp_upstream" "docs" {
  name                  = "docs"
  url                   = "https://mcp.example.com/mcp"
  credential_wo         = var.docs_mcp_key
  credential_wo_version = 1
  calls_per_minute      = 600
  # project             = "prj_…"   # at home in a workspace project: its members reach it by role
}

# Which of its tools are offered, each by the definition hash a person reviewed
# (`roll mcp upstream show docs` prints it), and how one is offered (docs/mcp.md, "As code").
resource "roll_mcp_upstream_pins" "docs" {
  upstream = roll_mcp_upstream.docs.id
  tools = {
    search = { hash = "9f2c…" }
    lookup = { hash = "c07e…", acknowledge = "5d1a…" }   # its findings, read
  }
}

resource "roll_mcp_tool_curation" "search" {
  upstream    = roll_mcp_upstream.docs.id
  name        = "search"
  alias       = "find_docs"
  constraints = jsonencode({ small = { limit = { max = 50 } } })
  depends_on  = [roll_mcp_upstream_pins.docs]
}

resource "roll_mcp_upstream_hook" "docs" {
  upstream    = roll_mcp_upstream.docs.id
  url         = "https://hooks.example.com/roll"
  secret_file = "${path.module}/.docs-hook-secret"   # 0600; never in the state
}

resource "roll_mcp_upstream_recording" "docs" {
  upstream       = roll_mcp_upstream.docs.id
  retention_days = 30
}

# Cards and IBANs in its answers masked before the hook, the recording or a model reads them.
resource "roll_mcp_upstream_mask" "docs" {
  upstream = roll_mcp_upstream.docs.id
  kinds    = ["card", "iban"]
}

# A stdio server roll runs on roll apps in a project.
resource "roll_mcp_upstream" "files" {
  name                  = "files"
  project               = "prj_…"
  credential_wo         = var.files_token
  credential_wo_version = 1
  stdio = {
    package = "npm:@acme/files-mcp@1.2.0"
    env     = "FILES_TOKEN"
    hosts   = ["api.acme.dev"]
  }
}

# An MCP server deployed as a roll apps service of the project, reached privately.
resource "roll_mcp_upstream" "tracker" {
  name                  = "tracker"
  project               = "prj_…"
  service               = "svc_…"
  service_path          = "/mcp"
  credential_wo         = var.tracker_token
  credential_wo_version = 1
}

# roll search (docs/search/README.md, "Terraform"): a cluster, a key for a client, a snapshot
# repository. The operator's token, an admin's, or a person's own (their clusters, within their caps).
resource "roll_search_cluster" "shop" {
  name      = "shop"
  flavor    = "elasticsearch"    # or opensearch; switched in place, data kept
  always_on = false              # or idle_timeout_s = 900; 0 is always on
  ip_allowlist = [
    { cidr = "203.0.113.0/24", description = "office" },
  ]
  lifecycle { prevent_destroy = true }   # a destroy is restorable for 7 days, but still a delete
}

resource "roll_search_api_key" "web" {
  cluster          = roll_search_cluster.shop.id
  name             = "web"
  role_descriptors = jsonencode({ reader = { indices = [{ names = ["products"], privileges = ["read"] }] } })
  expiration       = "90d"
  # or access = "data" | "admin" instead of role_descriptors (OpenSearch: .username and .password)

  # Keys don't carry over a flavor switch: make it again in the same apply.
  lifecycle { replace_triggered_by = [roll_search_cluster.shop.flavor] }
}

resource "roll_search_snapshot_repository" "backups" {
  cluster     = roll_search_cluster.shop.id
  name        = "backups"
  type        = "s3"                                    # gcs, azure
  settings    = { bucket = "acme-search", base_path = "shop" }
  credentials = { access_key = var.aws_key_id, secret_key = var.aws_secret }
}

# Relevance as code: an index's synonym filter names the set (`synonyms_set = "products"`), and a
# `rule` query or retriever names the ruleset.
resource "roll_search_synonyms_set" "products" {
  cluster = roll_search_cluster.shop.id
  name    = "products"
  rules = [
    { id = "tv", synonyms = "tv, television" },
    { id = "ipod", synonyms = "ipod => ipod, i-pod" },
  ]
}

resource "roll_search_query_ruleset" "promos" {
  cluster = roll_search_cluster.shop.id
  name    = "promos"
  rules = jsonencode([{
    rule_id  = "sale"
    type     = "pinned"
    criteria = [{ type = "exact", metadata = "query", values = ["sale"] }]
    actions  = { ids = ["sku-1", "sku-2"] }
  }])
}

data "roll_search_cluster" "logs" {
  name = "logs"                  # or id = "srch_…": .endpoint, .flavor, .version
}

# A key for this run only (Terraform 1.10+), in neither the plan nor the state, revoked when the
# run ends: for another provider that manages what's inside the cluster, or a provisioner.
ephemeral "roll_search_api_key" "deploy" {
  cluster    = roll_search_cluster.shop.id
  name       = "terraform"
  access     = "admin"
  expiration = "1h"
}

provider "elasticstack" {
  elasticsearch {
    endpoints = [roll_search_cluster.shop.endpoint]
    api_key   = ephemeral.roll_search_api_key.deploy.encoded
  }
}
```

- A machine client has exactly one of `oidc` and `public_jwk`: roll's third way, a secret it
  makes, isn't offered, so no secret lands in the state. A `rule` names its resources as
  `resources = "*"` or as `resource` blocks (`id`, optionally `index`, or `project`), never both;
  its other fields are roll_auth's scope names. Rules, `expires_at`, `ip_allow` and
  `rate_per_minute` change in place on the client's grant. A changed `oidc` or `public_jwk`
  rotates it, keeping its client id (`keep_old_for_s` keeps the old credential working that long).
  A new `name` replaces it. It isn't in a project, so the provider's `project` doesn't apply.
  Import it by its client id (`mcl_…`): `oidc` is read back except its `jwks` (roll only counts
  the pinned keys), and a `public_jwk` isn't read back at all, so when either is in the file the
  first apply after an import registers it again (a rotate).

- `roll_token` is a token with rules of any product, where `roll_secrets_token` writes one
  secrets rule for you. `rules` is JSON, the list `POST /v1/access/tokens` takes
  (docs/permissions.md, "The grant"): roll reads it, and a mistake in it is roll's error at apply
  (or at plan, through `data "roll_access_check"`). Its name, rules, `expires_at`, `ip_allow`,
  `rate_per_minute` and `ask_otherwise` change in place on the grant, so its secret stays. The
  secret is in `.token` (sensitive) from when it's made and is never read back: keep the state as
  private as the token, or use `roll_machine_client`, which has no secret. It needs the
  operator's token or one with `admin` on `access`, which makes and changes only rules it covers.
  Import it by its id (`tok_…`): everything but the secret.
- `data "roll_access_check"` asks roll what it would decide for one request (`POST
  /v1/access/check`): `decision` is `allow`, `ask` or `deny`, with the `product`, `action`,
  `resource` and `route` it was decided as. Give it `rules` (decided as a token made with them
  would be, and never stored), a `token` id, or neither (the provider's own credential). The
  operator's token asks about any rules and any token; a scoped one only about itself and rules
  within its own. Assert the answer in a `postcondition` or a `check` block: with `rules` from
  the file it's read at plan, so a change that grants too much fails before anything is applied.
  It decides against what exists in the roll it asks (a path names a real resource).
- `roll_access_policy` is roll's token policy (the operator's token; one per server, imported by
  `policy`). It owns every setting roll's policy has: one left out is off, and each is read back,
  so a change made outside Terraform shows as drift. `reviews_every_days` turns on access reviews
  (1 to 365; their clock keeps running through an apply that keeps them on). Destroying it changes
  nothing on roll: the policy stays as last applied, guardrails and reviews on (a warning says so).
  To turn a setting off, leave it out and apply before removing the resource. A setting of a newer
  roll that this provider doesn't have is left as it is.
  `approval_rules`, `agents_ask` and `never` (guardrails) are JSON, as `PUT /v1/access/policy`
  takes them. Removing or changing a guardrail, or setting `exempt_admins`, takes the operator's
  own token (`ROLL_ADMIN_TOKEN`), not an admin's.
- `roll_mcp_upstream` registers an MCP server behind roll's gateway. roll changes only its
  limits (`calls_per_minute`, `per_caller_per_minute`) and what a stdio server runs in place; a new `name`, `url`, `auth`,
  `project`, header or `credential_wo_version` registers it again, and the old one's pinned tools
  go with it. `project` (optional, `prj_…`) registers it at home in a workspace project
  (docs/mcp.md, "In a project"): the project's members reach it as their roles there allow, and a
  token of one of its admins may register it there (without a credential: only the operator's
  token sets one). Left out, it's the whole deployment's. roll has no route that moves an
  upstream between projects, so a new `project` registers it again there; while its project is
  deleted (and restorable) roll answers no project, and the state keeps the one it had. `credential_wo` is write-only (Terraform 1.11+): sealed by roll, never read back, never in
  the plan or the state, and the operator's token alone may set one. `url` is sensitive (plans
  show `origin`) and in the state though roll answers only its origin: a hosted server's URL with a key in its path makes the state as
  private as that key. Import it by its id (`mcpu_…`): the URL in the file is taken as roll's
  when it's at the origin roll shows. `stdio` instead of `url` registers a stdio server roll runs
  on roll apps in `project` (docs/mcp.md, "stdio servers"): what runs (an image pinned by digest,
  or a package at an exact version), its `args` and `hosts` change in place (roll deploys it
  again); its `env`, the variable `credential_wo` goes in, registers it again. `service` (with
  `service_path`, `/mcp` when left out) instead of `url` registers an MCP server deployed as a roll
  apps service of `project`, reached privately through roll apps (docs/mcp.md, "Upstreams"): only
  a service its project stands for, checked again at every request; a new `service` or
  `service_path` registers it again. Not in Terraform
  yet: an `oauth` upstream's client registered by hand (`auth = "oauth"` has roll find the
  authorization server and register itself), and its enterprise sign-in (`roll mcp upstream ema`).
- `roll_mcp_upstream_pins` is an upstream's review as code (docs/mcp.md, "As code"): its tools,
  prompts and resources pinned by the definition hash a person reviewed (`roll mcp upstream show`
  prints it), exactly those (a kind left out keeps what's offered). roll pins a hash only while
  the upstream still lists that definition, and a tool with findings only with `acknowledge` set
  to the findings digest read. When the upstream changes a definition, roll holds the tool: after
  a refresh it's out of `tools` and `unpinned` has the hash it lists now, so the plan pins it
  again and applying the reviewed hash is refused until a person reads the new one and puts it in
  the configuration. Destroying it pins nothing. Import it by the upstream's id.
- `roll_mcp_tool_curation` is how one pinned tool is offered (`kind = "prompt"` or `"resource"`:
  its alias and hidden alone): `alias`, `description`, `hidden`, a stricter `action`,
  `resource_arg` and argument `constraints` (JSON). A field left out is none, and destroying it
  clears them all. It needs the tool pinned: `depends_on` its pins. Import it as
  `<upstream>/<tool>` (or `<upstream>/prompt/<name>`).
- `roll_mcp_upstream_hook` and `roll_mcp_upstream_recording` set an upstream's hook and record its
  calls; both take the operator's token (or a project admin's session). roll makes the hook's
  signing secret and answers it once: it's written to `secret_file` (0600), or dropped with a
  warning, and never in the plan or the state. The hook's `url` is sensitive, and in the state as
  written. roll answers the hook's origin alone, so a new
  path at the same origin is no change, and another origin sets it again with a new secret.
  Import either by the upstream's id.
- `roll_mcp_upstream_mask` masks kinds of sensitive data (`card`, `iban`, `email`, `ssn`,
  `national_id`) in an upstream's answers; the same tokens set it. Every kind is found and marks
  the token private whether it's masked or not; destroying it masks nothing. Import it by the
  upstream's id.

- A search cluster's `name` replaces it; everything else changes in place (`PATCH`), `flavor`
  too: roll switches the cluster between Elasticsearch and OpenSearch keeping its id and its data
  (it reloads as soon as no request runs), where a replacement would delete it and make a new,
  empty one. What a switch doesn't keep: links made before it are reissued by roll (roll secrets'
  and roll apps' search links), and keys don't carry over, since an Elasticsearch API key isn't
  an OpenSearch user. A `roll_search_api_key` remembers the flavor it was made on and is gone
  from the state once the cluster's differs, so the next apply makes it again; give it
  `lifecycle { replace_triggered_by = [roll_search_cluster.<name>.flavor] }` to make it again in
  the same apply as the switch.
  `always_on` and `idle_timeout_s` are one setting: either decides the other, and turning
  `always_on` off without a timeout goes back to the node's default. Settings left out keep what
  roll has, except `ip_allowlist`, which Terraform owns: left out, it's empty (anyone). Entries
  stay as written (`10.1.2.3/8`) while roll keeps them canonical (`10.0.0.0/8`). There's no
  version argument: roll answers as one Elasticsearch and one OpenSearch version per node (the
  computed `version`). Destroying a cluster deletes it; `roll search clusters restore` brings it
  back within the node's retention window (7 days by default). There's no `deletion_protection`:
  roll has no such setting to enforce it, so use `lifecycle { prevent_destroy = true }`. A
  create past a person's caps (50 clusters, 2 always-on by default), or a change that makes one
  always-on past them, fails with the cap, the count and the operator's flag that raises it.
  `password` is the cluster's own, from when it's made (not after an import); give clients a key.
  Import a cluster by its id or its name.
- A search API key never changes in place: every argument replaces it, and destroying it revokes
  it. Without `role_descriptors` it is made through roll's keys route (`access`, `data` by
  default, as `roll search keys create`); with them through the cluster's own
  `_security/api_key` (Elasticsearch only), encoded as roll encodes its keys
  (`base64(<id>@<cluster>:<key>)`). `encoded` (OpenSearch: `password`) is sensitive and in the
  state; the ephemeral `roll_search_api_key` keeps it out (revoked when the run closes). It
  isn't importable: its secret shows only once.
- Reading a search key or repository never wakes a sleeping cluster: a key is gone with its
  cluster or past its expiry, and on a loaded cluster a key revoked elsewhere, or a repository
  changed or removed elsewhere, shows in the plan. A repository's `credentials` are never read
  back (roll seals them apart from its settings), and only the `settings` in the configuration
  are compared. Import a repository as `srch_…/<name>`; the first apply registers it again with
  the configuration's credentials. Keys made with `role_descriptors`, repositories and the key
  check use the cluster's console route (`admin` for a scoped token); the keys route is
  `reveal`, creates `write`, changes `admin`, destroys `delete`.
- TODO (roll search): remote-cluster links (#347's `/v1/search/clusters/{id}/remotes/{alias}`) and
  allowed origins (browser search), once each is on main.

- An app's variable isn't read back (a sealed one never shows again): a change made outside
  Terraform is put back only when the value in the file changes. Its value lands in the state.

- A service's `run` and `build` are JSON (`jsonencode({...})`) with the API's own field names
  (docs/apps/http-api.md's `Run` and `Build`), sent as `roll apps set --set FIELD=JSON` sends
  them. They're compared by meaning: other key order, other spacing or `15.0` for `15` plans no
  change. Only the keys the file names are read back, at any depth: one of them changed outside
  Terraform shows as a change and is put back, while roll's defaults for everything else (and a
  key roll adds inside an object the file wrote) never show as one. A key taken out of the file,
  or set to `null`, goes back to roll's default at the next apply. `type`, `port`, `start`,
  `min_instances`, `max_instances` and `memory_mb` are attributes and refused in `run`;
  `schedule` goes in either, not both. An imported service comes in with `run` and `build`
  unset, so the first apply after it sends the file's.

- An environment's `settings` is JSON with its PUT's own field names (`EnvironmentPut`),
  compared by meaning as `run` is, and sent when it changes. It's never read back: the API
  answers some settings in another shape than it takes them (`maintenance`, `allow_ips`,
  `access`) and leaves others out while they're off, so a setting changed outside Terraform
  isn't seen until the file changes. A key taken out is left as it is: set it to `null` (or
  `false`) first to turn it off.

- An environment's password and access token aren't `settings`' to hold, since the plan shows
  `settings` and the state keeps it: `access.password` and `access.token` are refused there and
  go in `access_password_wo` and `access_token_wo` (write-only, Terraform 1.11+; bump
  `access_password_wo_version` or `access_token_wo_version` to send a new one). roll takes an
  environment's `access` whole, so with either set the environment's access is this resource's:
  write the rest of it (`signed_in`, `sso`, `callers`…) in `settings`' `access`, and every
  apply sends them together, so an access changed outside Terraform is put back by the next one.
  roll keeps the password's hash when the same one comes again, so its visitors stay signed in.
  Taken out with its version, the password
  goes; with no `access` left in `settings` either, the environment is open again. A state made
  before this (a password inside `settings`) loses it at the next apply, once the file has moved
  it.

- `name = "production"` takes over the environment the service came with: its branch stays
  `roll_app_service`'s, and destroying the resource leaves production and its settings as they
  are. `wait_for_ci` is sent only when the file sets it, on any environment: left out, it's read
  and never written, so taking production over leaves it waiting for CI if it was, and taking
  the line out of the file changes nothing (set `false` to turn it off).

- A service's `run` settings roll leaves out of its answers at their default (`public = true`,
  `restart = "always"`, `rollout.overlap = true`) plan no change when the file names them.

- A log drain's URL and headers are sealed by roll, which answers only the host and the headers'
  names. `headers_wo` is write-only (Terraform 1.11+): never in the plan or the state, and sent
  whenever `headers_wo_version` changes, replacing every header the drain has. `url` is for a
  URL that carries no credential: it's kept in the state as written (sensitive) and a login in it
  (`https://user:password@…`) is refused; a URL with a login or a token goes in `url_wo`
  (write-only, with `url_wo_version`). A new `url`, a bumped `url_wo_version`, a new `format`,
  `bucket` or `search` is a new drain, with a new id and signing secret. `bucket`, `prefix`,
  `search`, `namespace` and `retention_days` aren't read back either. A change made to any of
  these outside Terraform isn't detected. A search drain's `metrics` (each minute's requests,
  latency, CPU, memory and instances into the cluster's metrics data stream; on when left out)
  is read back and changes in place.
  - Its signing secret (`.secret`, sensitive) is kept in the state: roll gives it once, when the
    drain is made, and whoever receives an `ndjson` or `otlp` drain's batches needs it to check
    `X-Roll-Signature-256`. The token needs reveal on the project's apps: the answer carries it.
  - Import it as `prj_…/<id>`: its URL, headers and secret don't come with it. The first apply
    after it takes the file's URL as it is without sending it (roll changes none in place),
    unless its host isn't the one roll answers, which plans a new drain. It sends the file's
    `headers_wo`, if there are any, replacing the headers the drain came with; leave
    `headers_wo` out to keep them. A `url_wo_version` set for the first time after an import
    makes nothing again either.
  - Moving a drain from `url` to `url_wo` keeps the drain when `url_wo` is the URL `url` had, and
    makes it again when it's another one (a token added to it, say): the old URL would stay
    otherwise. Moving from `url_wo` to `url` can't be compared (the state never had `url_wo`), so
    the drain keeps its URL and the plan warns; replace it if the URL changed.
  - `services` (here and on `roll_app_notification`) takes ids (`svc_…`): a name is refused,
    since roll answers its id and Terraform would call that an inconsistent result.
  - A state made before `headers_wo` (`headers` in the state) is upgraded: the headers leave it,
    and so does a `url` with a login in it. Rename `headers` to `headers_wo` and add
    `headers_wo_version`; the next apply sends them once more.

- `roll_app_status_page` is the project's one page: its title and items (a service by id, an
  environment, production when left out, and one check or heartbeat by name), changed in place
  and read back; none shows every check and heartbeat. Its incidents (and its own domain) aren't
  configuration. Making or changing it takes admin on the project's apps: it makes the project's
  service names public. Import it as `prj_…`.

- `roll_app_registry_login` is an image service's private registry login (one a service).
  `password_wo` is write-only (Terraform 1.11+) and roll never answers it, so a change made to it
  elsewhere isn't detected; the API takes no login without its password, so every change to the
  login (its username, server, kind or region, or a bumped `password_wo_version`) sends the
  file's password with it. A login removed elsewhere, or dropped by roll when the image moves to
  another registry, plans a new one. Import it as `svc_…`: the first apply after it with a
  `password_wo_version` sends the file's login. A service's first deploy starts when it's made,
  before this resource exists: give the service its login in `registry_wo` (Railway's
  `registry_credentials`), sent in the create, and keep this resource beside it to rotate it.
  `registry_wo` is write-only, all of it, and only ever sent when the service is made: a change to
  it plans nothing.

- `roll_app_deploy_hook` is an environment's deploy hook (one an environment). Its URL is the
  credential, and roll shows it once, when it's made: `.url` is kept in the state (sensitive) from
  that answer and never read back. Changing `rotation` makes a new URL in place and the old one
  stops working; a hook revoked elsewhere (roll revokes a leaked one) plans a new one. Import it
  as `svc_…/<environment>`, without its URL: change `rotation` to have one in the state. Two of
  them on one environment take each other's place.

- Identities, syncs and tokens don't change in place: every attribute replaces them, and so do
  `roll_secrets_ca`, `roll_secrets_ssh_ca`, `roll_secrets_transit_key` and
  `roll_secrets_outside_database` (whose `admin_url_wo` is write-only: bump
  `admin_url_wo_version` to register it again).
- A sync's `target` is sensitive: plans and diffs show none of it, since a `webhook`'s or
  `notify`'s `url` is often a deploy hook with its token in the path. roll lists a target by host
  only and the provider never reads it back, so it's in the state as written.

- Rotators, audit sinks, GitHub Apps, AWS roles and users and cloud accounts import by
  `prj_…/<id>` (or the id alone, in the provider's project); the required keys and the KMS key by
  `prj_…`. A write-only credential (`token_wo`, `private_key_wo`) and a once-shown `secret` aren't
  imported: the first apply after an import with a `…_wo_version` in the file registers it again
  (a replace), and a rotator's `rotate_secret` there rotates its secret into the state. A rotator's
  URL isn't read back either (only its host): the first apply sends it again (`url`, or `url_wo`
  with its `url_wo_version`), in place.
- A rotator's name and URL, an AWS role's name, ARN and trust, and an AWS user's name and role
  change in place; their other attributes, and every attribute of a sink, an App or a cloud
  account, replace them. An audit sink's `url` is sensitive, and in the state as written. A
  rotator's `url` is in the plan and the state (sensitive), so a URL that
  carries a token goes in `url_wo` instead (write-only, Terraform 1.11+; bump `url_wo_version` to
  send a new one, in place).
- `roll_secrets_required_keys` owns the project's whole list: a key left out isn't required, and a
  second one on the same project undoes the first. Write folders without a trailing `/` (roll keeps
  them so, and an import reads them so). Destroying it requires nothing.
- `roll_secrets_kms_key` checks roll can use the key when it's set; destroying it unwraps the data
  key, so KMS must still answer.
- `roll_secrets_project` writes only the settings that differ from roll's, and destroying it leaves
  them (and the project) as they are.
- `roll_secrets_policy` is roll secrets' policy of floors for every project (the operator's token
  or an admin's; one per server, imported by `policy`). It owns the whole policy: a floor left out
  has none, and destroying it removes every floor.

- A notification target's URL is never read back, and a new URL is a new target. A webhook's
  signing secret is in `.secret` from when it's made. Filters left out are the defaults.

- A key's value is read back on refresh, references as written, so a change made outside
  Terraform shows in the plan (the token needs `reveal`).
- In a protected environment a write opens a change request for someone else to approve, and
  Terraform reports it as an error.
- Values in `roll_secret`'s `value` and the data source land in Terraform's state: keep the state as
  private as the values, or use `ephemeral "roll_secrets_values"` and `value_wo`, which never do.
- Sensitive only hides a value from plans, diffs and output: as Terraform's own docs say, the state
  still holds every sensitive attribute in plain text (a sync's `target`, an upstream's or hook's
  `url`, a once-shown `secret` or `token`). Keep the state in an encrypted backend that only the
  people and CI who apply can read. Write-only attributes (`…_wo`) and ephemeral resources are the
  ones that never reach it.
- The provider never follows a redirect: Go would send the token again to the same host over
  plain http, and a 307 or 308 would send a value's body again wherever it points. rolld answering
  one is an error; set `api_url` to rolld's own URL. Calls time out after 60 s.

Tests: `TF_ACC=1 go test ./...` with `terraform` on `PATH` (CI's `terraform` job).
