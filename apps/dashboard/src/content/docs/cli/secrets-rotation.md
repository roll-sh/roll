---
title: "roll secrets: rotation, syncs, backups"
description: "The roll secrets commands for credentials of other services, certificates, syncs to other platforms, leases and backups."
---

The 124 commands here are in version 0.1.2 of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as `--json`, aren't repeated.

## roll ssh

SSH with an environment's short-lived certificate (an SSH CA's `ssh` link): the key and certificate go to a private temporary directory for the session, then are deleted: `roll ssh -e production -- deploy@db1.example.com`.

```text
roll ssh [OPTIONS] <ARGS>...
```

- `<ARGS>...`: ssh's own arguments: the destination, a command, options
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--cert <CERT>`: The key holding the certificate [default: SSH_CERT]
- `--identity <IDENTITY>`: The key holding the private key [default: SSH_KEY]
- `--key <KEY>`: Your own key instead (its .pub file; the private half stays in your agent or on disk): an SSH CA certifies it for this session, for --principal
- `--ca <CA>`: With --key: the SSH CA that certifies it
- `--principal <PRINCIPALS>`: With --key: the logins to certify it for

## roll secrets rotate

Rotate a linked secret's credential.

```text
roll secrets rotate [OPTIONS] <KEY>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets rotations

Every managed credential roll issues and rotates: its environment, keys, resource, schedule, next due date, and why its last scheduled rotation failed. Fails when one is failing.

```text
roll secrets rotations [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--rotate-due <DAYS>`: Rotate, in this run, every one due within this many days or failing (an operator's maintenance window); reports each, and fails if one does
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets rotators ls

```text
roll secrets rotators ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets rotators add

Register a rotator. Its URL is read from stdin, never an argument (it may carry a token). Prints its signing secret (`whsec_…`) once: put it in the endpoint.

```text
roll secrets rotators add [OPTIONS] <NAME>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--test`: Ask it to test each value it issues before roll serves it (`{"action": "test"}`); a refusal revokes the value and keeps the old one
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets rotators update

Rename a rotator (its id or name), point it at a new URL (`--url`: read from stdin, checked as adding one is; you become its maker), or turn its test step on or off.

```text
roll secrets rotators update [OPTIONS] <ID>
```

- `--name <NAME>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--url`: Read a new URL from stdin
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--test <TEST>`: `--test true` or `--test false`: whether each value it issues is tested first [possible values: true, false]

## roll secrets rotators rotate

A new signing secret, printed once: it signs every call from now on.

```text
roll secrets rotators rotate [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets rotators rm

```text
roll secrets rotators rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets leases

The leases of dynamic credentials (`--renew ID`, `--revoke ID`).

```text
roll secrets leases [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--renew <RENEW>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--revoke <REVOKE>`
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets databases ls

```text
roll secrets databases ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets databases add

Register a database: its admin URL (postgres://admin:…@host:5432/db, mysql://…, sqlserver://…, clickhouse://…, rabbitmq://…, rediss://…, mongodb+srv://…, elasticsearch://…, opensearch://… or cassandra://…) on stdin; two login roles that take turns (managed links), a group dynamic logins join, or both.

```text
roll secrets databases add [OPTIONS] <NAME>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--role <ROLES>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--group <GROUP>`: The role each dynamic lease's login joins (its grants)
- `--ca <CA>`: The server's CA certificates (PEM file), when the system's don't cover it (Amazon RDS)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--gateway <GATEWAY>`: Reach it through one of the project's gateways (gw_…): it may have a private address

## roll secrets databases set

Change a registration in place: its name, its CA, or (--url) its admin URL from stdin, checked before it's kept.

```text
roll secrets databases set [OPTIONS] <ID>
```

- `--name <NAME>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--ca <CA>`: The server's CA certificates (PEM file); --no-ca clears them
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--no-ca`
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--url`: Read a new admin URL from stdin (after its password changed elsewhere)

## roll secrets databases rotate-admin

Rotate the admin URL's own password to one only roll knows, as Vault's rotate-root.

```text
roll secrets databases rotate-admin [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets databases rm

```text
roll secrets databases rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets atlas ls

```text
roll secrets atlas ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets atlas add

Register an Atlas project: roll takes a token as the organization service account `--client-id` (its secret on stdin); two users managed links rotate in turn (`--user` twice), the roles dynamic users get (`--role role@db[.collection]`), or both.

```text
roll secrets atlas add [OPTIONS] --group-id <GROUP_ID> --client-id <CLIENT_ID> <NAME>
```

- `--group-id <GROUP_ID>`: The Atlas project's id (24 hex digits; the Admin API's groupId)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--client-id <CLIENT_ID>`: The service account's client id (mdb_sa_id_…)
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--user <MANAGED_USERS>`: A database user managed links rotate (give two: they take turns)
- `--role <ROLES>`: A role dynamic users get, as role@db or role@db.collection

## roll secrets atlas replace

Replace the service account's secret with a new one of the same account, read from stdin (never an argument): roll takes a token with it first, and the registration is yours from then on. Revoke the old secret at Atlas after.

```text
roll secrets atlas replace [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets atlas rm

```text
roll secrets atlas rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets snowflake ls

```text
roll secrets snowflake ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets snowflake add

Register an account: roll signs in as `--admin-user` with its key pair; a managed user (`--user`), the roles dynamic users get (`--role`, the first their default), or both.

```text
roll secrets snowflake add [OPTIONS] --account <ACCOUNT> --admin-user <ADMIN_USER> --key <KEY> <NAME>
```

- `--account <ACCOUNT>`: The account identifier (myorg-myaccount, or a locator such as xy12345.us-east-2.aws)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--privatelink`: Reach it at <account>.privatelink.snowflakecomputing.com
- `--admin-user <ADMIN_USER>`: The user roll signs in as (its RSA_PUBLIC_KEY is the key's public half)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--admin-role <ADMIN_ROLE>`: The role roll's statements run as (default: the admin user's default role)
- `--key <KEY>`: The admin user's private key: a PEM file (PKCS#8 unencrypted, or PKCS#1), or - for stdin
- `--auth <AUTH>`: key_pair (default) or password: how the users roll hands out sign in [default: key_pair]
- `--user <MANAGED_USER>`: The service user managed links rotate
- `--role <ROLES>`: A role dynamic users are granted

## roll secrets snowflake replace

Replace the admin user's private key: roll signs in with it first, and the account is yours from then on. Set its public key as the admin user's RSA_PUBLIC_KEY_2 before, and unset the old one after.

```text
roll secrets snowflake replace [OPTIONS] --key <KEY> <ID>
```

- `--key <KEY>`: The new private key: a PEM file (PKCS#8 unencrypted, or PKCS#1), or - for stdin
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets snowflake rm

```text
roll secrets snowflake rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets saas ls

```text
roll secrets saas ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets saas add

Register a vendor credential, read from stdin (never an argument).

```text
roll secrets saas add [OPTIONS] --vendor <VENDOR> <NAME>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--vendor <VENDOR>`: sendgrid, twilio, okta, entra, auth0, gitlab, openai, datadog, cloudflare, databricks, confluent, sonarqube, jenkins, salesforce, prismacloud, paddle or cognito
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--scope <SCOPES>`: A scope each key gets: SendGrid's (none: full access), GitLab's (one at least) or a Datadog application key's (none: its user's permissions)
- `--account-sid <ACCOUNT_SID>`
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--domain <DOMAIN>`: Okta's org host (acme.okta.com), Auth0's tenant domain (acme.us.auth0.com) or a Salesforce org's My Domain host (acme.my.salesforce.com)
- `--app-id <APP_ID>`: The Okta app, or the Salesforce external client app (0xI…), whose secret rotates
- `--tenant <TENANT>`
- `--client-id <CLIENT_ID>`: The app roll signs in as (Entra, Auth0), or the Cognito app client whose secrets rotate
- `--object-id <OBJECT_ID>`: The Entra application whose secret rotates (its object id)
- `--app-client-id <APP_CLIENT_ID>`: The Auth0 app whose secret rotates
- `--host <HOST>`: A self-managed GitLab's host (default gitlab.com), a Databricks workspace's, a SonarQube Server's (default sonarcloud.io) or a Jenkins controller's
- `--gitlab-project <GITLAB_PROJECT>`: The GitLab project whose access tokens rotate: its id or group/project
- `--gitlab-group <GITLAB_GROUP>`: The GitLab group whose access tokens rotate: its id or path
- `--access-level <ACCESS_LEVEL>`: Each GitLab token's role: 10 guest, 20 reporter, 30 developer, 40 maintainer (the default), 50 owner (groups)
- `--expires-days <EXPIRES_DAYS>`: Each GitLab token's lifetime in days (default 365), or a SonarQube token's, a Prisma Cloud access key's or a Paddle secret's (none: no end, or the Paddle key's own)
- `--openai-project <OPENAI_PROJECT>`: The OpenAI project (proj_…) whose service account keys rotate
- `--site <SITE>`: Datadog's site (default datadoghq.com; datadoghq.eu, us3.datadoghq.com…)
- `--key <KEY>`: Which Datadog keys rotate: api or application
- `--account-id <ACCOUNT_ID>`: The Cloudflare account whose tokens rotate (none: your user's)
- `--lifetime-days <LIFETIME_DAYS>`: Each Databricks token's lifetime in days (default 90)
- `--owner <OWNER>`: The Confluent service account or user (sa-…, u-…) whose keys rotate
- `--resource <RESOURCE>`: The Confluent resource the keys are for (lkc-…; none: Cloud API keys)
- `--confluent-environment <CONFLUENT_ENVIRONMENT>`: The Confluent environment of --resource (env-…)
- `--sonar-kind <SONAR_KIND>`: Which SonarQube tokens rotate: user (the default), global_analysis or project_analysis (analysis tokens on a SonarQube Server only)
- `--sonar-project <SONAR_PROJECT>`: The SonarQube project a project_analysis token analyses (its key)
- `--jenkins-user <JENKINS_USER>`: The Jenkins user whose API tokens rotate
- `--consumer-id <CONSUMER_ID>`: The Salesforce app's OAuth consumer whose key and secret rotate
- `--prisma-api <PRISMA_API>`: Prisma Cloud's API host for the tenant (api.prismacloud.io, api2.eu.prismacloud.io…)
- `--service-account <SERVICE_ACCOUNT>`: The Prisma Cloud service account whose access keys rotate
- `--prisma-id <PRISMA_ID>`: The Prisma Cloud tenant's Prisma id (for an access key that reaches several tenants)
- `--api-key-id <API_KEY_ID>`: The Paddle API key (apikey_…) that rotates itself
- `--region <REGION>`: The Cognito user pool's AWS region (eu-west-1)
- `--user-pool-id <USER_POOL_ID>`: The Cognito user pool (eu-west-1_…)
- `--aws-role <AWS_ROLE>`: The project's AWS role (awr_…) roll acts as for Cognito
- `--retire-original`: Cognito: a rotation that finds the app client's two slots full deletes the secret that isn't roll's current one (the client's original), once roll's has been in use for its grace period. Without it roll never deletes a secret it didn't make
- `--credential-expires <CREDENTIAL_EXPIRES>`: When the registered credential ends at the vendor: a date (2027-03-31), RFC 3339 or how long from now (90d)

## roll secrets saas update

Change a registration in place: its name, when its credential ends, or the credential itself (`--credential-stdin`: read from stdin, never an argument), checked with the vendor before it replaces the old one. Linked keys keep working; their next rotation uses it.

```text
roll secrets saas update [OPTIONS] <ID>
```

- `--name <NAME>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--credential-stdin`: Read a new credential from stdin
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--credential-expires <CREDENTIAL_EXPIRES>`: When the credential ends at the vendor: a date (2027-03-31), RFC 3339, how long from now (90d), or never. A new credential without it has no end date
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--retire-original`: Cognito: turn on deleting the client's original secret when both slots are full (as `add --retire-original`; only the registration's maker can)
- `--no-retire-original`: Cognito: turn it off again

## roll secrets saas rm

```text
roll secrets saas rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets aws-roles ls

```text
roll secrets aws-roles ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets aws-roles add

Register a role: its trust policy lets roll's role assume it with `sts:ExternalId = roll-secrets:<project>`, or (`--oidc`) trusts roll's issuer with `aud = sts.amazonaws.com` and `sub = roll-secrets:<project>` (no AWS credential of roll's).

```text
roll secrets aws-roles add [OPTIONS] <NAME> <ROLE_ARN>
```

- `--oidc`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets aws-roles rm

```text
roll secrets aws-roles rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets aws-users ls

```text
roll secrets aws-users ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets aws-users add

Register an IAM user: roll manages its keys as `--role` (an AWS role's id or name), whose policy allows iam:ListAccessKeys, CreateAccessKey and DeleteAccessKey on it.

```text
roll secrets aws-users add [OPTIONS] --role <ROLE> <NAME> <USER>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--role <ROLE>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets aws-users rm

```text
roll secrets aws-users rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets clouds ls

```text
roll secrets clouds ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets clouds add-gcp

A GCP service account behind a workload identity pool provider for roll's issuer.

```text
roll secrets clouds add-gcp [OPTIONS] --audience <AUDIENCE> --service-account <SERVICE_ACCOUNT> <NAME>
```

- `--audience <AUDIENCE>`: The provider: //iam.googleapis.com/projects/<number>/locations/global/workloadIdentityPools/<pool>/providers/<provider>
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--service-account <SERVICE_ACCOUNT>`
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets clouds add-azure

An Entra app with a federated credential for roll's issuer.

```text
roll secrets clouds add-azure [OPTIONS] --tenant <TENANT> --client-id <CLIENT_ID> <NAME>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--tenant <TENANT>`
- `--client-id <CLIENT_ID>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--scope <SCOPE>`: What its tokens are for (https://management.azure.com/.default by default)

## roll secrets clouds rm

```text
roll secrets clouds rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets github-apps ls

```text
roll secrets github-apps ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets github-apps add

Register an App's installation: the App's private key (the PEM GitHub gave) on stdin. roll gets a token once (and revokes it) to check.

```text
roll secrets github-apps add [OPTIONS] --app-id <APP_ID> --installation <INSTALLATION> --repo <REPOSITORIES> --permission <PERMISSIONS> <NAME>
```

- `--app-id <APP_ID>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--installation <INSTALLATION>`
- `--api-base <API_BASE>`: GitHub Enterprise Server's API (https://github.example.com/api/v3)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--repo <REPOSITORIES>`: A repository tokens may reach at most (repeat it)
- `--permission <PERMISSIONS>`: A permission tokens may have at most, `name:level` (`contents:read`; repeat it)

## roll secrets github-apps replace

Replace the App's private key, read from stdin (never an argument): roll gets a token with it first, and the App is yours from then on. Tokens already out keep working until they end.

```text
roll secrets github-apps replace [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets github-apps rm

```text
roll secrets github-apps rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets kubernetes

Pull the environment's folder into Kubernetes with External Secrets Operator: makes a token for it and prints the token's Secret, a SecretStore and an ExternalSecret (`| kubectl apply -f -`).

```text
roll secrets kubernetes [OPTIONS]
```

- `--name <NAME>`: The Secret ESO writes, and the prefix of the others (default: the environment's)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--namespace <NAMESPACE>`
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--refresh <REFRESH>`: How often ESO reads again (each read is audited) [default: 1h]
- `--url <URL>`: roll's URL as the cluster reaches it (default: this CLI's)
- `--ttl-days <TTL_DAYS>`: Days until the token expires

## roll secrets kubernetes-clusters ls

```text
roll secrets kubernetes-clusters ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets kubernetes-clusters add

Register a cluster: its API server's https:// URL, and on stdin a service account token that may create tokens (`create` on `serviceaccounts/token`).

```text
roll secrets kubernetes-clusters add [OPTIONS] --namespace <NAMESPACES> <NAME> <API_URL>
```

- `--ca <CA>`: The cluster's CA certificates (PEM file), when its API server's certificate isn't publicly trusted: then only it is trusted, for this cluster's calls
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--namespace <NAMESPACES>`: A namespace links may name: a name, a prefix and * (`team-*`), or * for any. Repeat it
- `--cluster-wide`: Let links' role_rules make cluster-wide roles (a ClusterRole and its binding)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets kubernetes-clusters set

Change where a cluster's links may reach: its namespaces (all of them, repeated), whether roles may be cluster-wide, or both. Links already set outside are refused at their next issue.

```text
roll secrets kubernetes-clusters set [OPTIONS] <ID>
```

- `--namespace <NAMESPACES>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--cluster-wide <CLUSTER_WIDE>`: [possible values: true, false]
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets kubernetes-clusters replace

Replace the admin token, read from stdin (never an argument): the API server takes it first, and the cluster is yours from then on.

```text
roll secrets kubernetes-clusters replace [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets kubernetes-clusters rm

```text
roll secrets kubernetes-clusters rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets directories ls

```text
roll secrets directories ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets directories add

Register a directory: the bind account's password on stdin; one or two managed accounts (two take turns), a base for dynamic users (and the groups they join), or both.

```text
roll secrets directories add [OPTIONS] --url <URL> --bind-dn <BIND_DN> <NAME>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--url <URL>`: ldaps://host[:636], or ldap://host[:389] (StartTLS, always)
- `--bind-dn <BIND_DN>`: The account roll binds as (it may reset the managed accounts' passwords and make users)
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--flavor <FLAVOR>`: openldap or active_directory [default: openldap]
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--account <ACCOUNTS>`
- `--user-base-dn <USER_BASE_DN>`: Where each dynamic lease's user is made (cn=roll-<lease>,<it>)
- `--group <GROUPS>`: A group each dynamic user joins
- `--gateway <GATEWAY>`: Reach it through one of the project's gateways (gw_…): it may have a private address
- `--ca <CA>`: The server's CA certificates (PEM file), when the system's don't cover it

## roll secrets directories replace

Replace the bind account's password, read from stdin (never an argument): roll binds with it first, and the directory is yours from then on. Change it in the directory before.

```text
roll secrets directories replace [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets directories rm

```text
roll secrets directories rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets gateways ls

```text
roll secrets gateways ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets gateways add

Make a gateway; its roll token is printed once (give it to `up` as ROLL_GATEWAY_TOKEN).

```text
roll secrets gateways add [OPTIONS] <NAME>
```

- `--no-token`: No token: the gateway logs in through a workload identity made for it instead
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets gateways rm

```text
roll secrets gateways rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets gateways up

Run a gateway inside the private network: one WebSocket out to roll, and streams only to what --allow lists (the token from ROLL_GATEWAY_TOKEN or --token-file, or --identity with --oidc-token-file).

```text
roll secrets gateways up [OPTIONS] --gateway <GATEWAY>
```

- `--gateway <GATEWAY>`: The gateway's id (gw_…)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--allow <ALLOW>`: HOST:PORT, *.SUFFIX:PORT or CIDR:PORT (IPv6 in brackets), where PORT may also be a range LOW-HIGH (both included, 1-65535) or *; repeat it
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--allow-file <ALLOW_FILE>`: A file of allow-list entries, one a line (# comments)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--token-file <TOKEN_FILE>`: A file holding the gateway's roll token (else ROLL_GATEWAY_TOKEN)
- `--identity <IDENTITY>`: Log in through this workload identity (idn_…) instead of a token
- `--oidc-token-file <OIDC_TOKEN_FILE>`: The OIDC token file the identity logs in with, read again at each login (Kubernetes' projected token)

## roll secrets cas ls

```text
roll secrets cas ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas add

Make a CA that signs for these domains (and every name under them).

```text
roll secrets cas add [OPTIONS] --domain <DOMAINS> <NAME>
```

- `--domain <DOMAINS>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--allow-ip`: IP addresses too
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--max-days <MAX_DAYS>`: The longest a certificate lives (days, 397 at most; 90 by default)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--environment <ENVIRONMENTS>`: An environment it links in, linked by whoever may write there, who may also have it sign a CSR (repeatable). None: any, linked (and signing) by whoever may write the whole project
- `--intermediate`: An intermediate under your own root: prints its CSR (or writes it to --csr) for the root to sign; it signs nothing until `roll secrets cas chain` installs the certificate
- `--csr <CSR>`: Where an intermediate's CSR goes (stdout by default)

## roll secrets cas chain

Install an intermediate's certificate signed by your root (PEM file), with the certificates above it up to the root: the CA becomes active.

```text
roll secrets cas chain [OPTIONS] <ID> <CERTIFICATE>
```

- `--chain <CHAIN>`: The certificates above it, up to and including the root (PEM file)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--unconstrained`: Take a certificate without name constraints within the CA's domains: only for a root that constrains this CA elsewhere (shown on the CA, audited, asked at every renewal)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas renew

Renew a root CA: a new certificate with the same subject (ten years, or --days), on the same key, or with --rekey a new one, cross-signed with the old both ways. Prints the new certificate for clients to trust; certificates the old root signed keep verifying.

```text
roll secrets cas renew [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--rekey`: A new key (its certificate cross-signed by the old one while that lasts)
- `--days <DAYS>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas cert

Print a CA's certificate (PEM), for clients to trust.

```text
roll secrets cas cert [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas sign

Sign a CSR (PEM, from a file or stdin) for names the CA allows; prints the certificate. The private key never leaves where the CSR was made.

```text
roll secrets cas sign [OPTIONS] <ID> [CSR]
```

- `[CSR]`: [default: -]
- `--days <DAYS>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--ttl-minutes <TTL_MINUTES>`
- `--chain`: Also print the CA's certificate after it (a chain file)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--environment <ENVIRONMENT>`: Sign as a writer of this environment, one the CA lists (`cas add --environment`), rather than of the whole project

## roll secrets cas certs

The certificates a CA signed that haven't expired.

```text
roll secrets cas certs [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas revoke

Revoke a certificate (on the CA's CRL until it expires), with RFC 5280's reason if given: the CRL and OCSP answers carry it.

```text
roll secrets cas revoke [OPTIONS] <ID> <SERIAL>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--reason <REASON>`: [possible values: keyCompromise, caCompromise, affiliationChanged, superseded, cessationOfOperation]
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas acme eab add

A new binding: prints its key id and HMAC key (shown once), the directory URL and a cert-manager ClusterIssuer.

```text
roll secrets cas acme eab add [OPTIONS] <CA>
```

- `--name <NAMES>`: Names its accounts may order (each takes every name under it); the CA's whole policy by default
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--days <DAYS>`: Days until it stops working (until revoked by default)
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--label <LABEL>`
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas acme eab ls

The CA's directory URL and bindings.

```text
roll secrets cas acme eab ls [OPTIONS] <CA>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas acme eab rm

Revoke a binding: every account made with it stops at once.

```text
roll secrets cas acme eab rm [OPTIONS] <CA> <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas acme pre-authorize

Make a binding's names valid without a challenge (on|off): its key is then the whole proof.

```text
roll secrets cas acme pre-authorize [OPTIONS] <CA> <STATE>
```

- `<STATE>`: [possible values: on, off]
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas devices add

Add devices from a file (or - for stdin): one identifier a line, or CSV `identifier,label,end` (the end YYYY-MM-DD, optional). One already on it gets the new label and end.

```text
roll secrets cas devices add [OPTIONS] <CA> <FILE>
```

- `--label <LABEL>`: A label for every device the file doesn't label
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--days <DAYS>`: Days until every device the file gives no end leaves the inventory by itself
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas devices ls

The inventory, in identifier order.

```text
roll secrets cas devices ls [OPTIONS] <CA>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--prefix <PREFIX>`: Only identifiers that start with this
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas devices rm

Take devices off: their orders stop at once, and the certificates they got through the inventory are revoked.

```text
roll secrets cas devices rm [OPTIONS] <CA> [IDENTIFIERS]...
```

- `--file <FILE>`: A file of identifiers (one a line or CSV, as add takes), or - for stdin
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas est add

A new enrolment binding, a one-time code by default: its username and password (shown once) and the CA's EST base URL. Codes are printed only to a terminal; otherwise `--out FILE` writes them to a new 0600 CSV.

```text
roll secrets cas est add [OPTIONS] <CA>
```

- `--name <NAMES>`: Names it may enrol (each takes every name under it); the CA's whole policy by default
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--days <DAYS>`: Days until it stops working (until revoked by default)
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--uses <MAX_USES>`: Enrolments it makes (simpleenroll; reenrolls take none); one by default
- `--reusable`: No cap on its enrolments: its password enrols until it's revoked or ends
- `--count <COUNT>`: Make this many one-time codes at once (1–1000), the same names and end
- `--out <OUT>`: Write the codes to this new file (CSV: username,password,base), readable only by you
- `--label <LABEL>`
- `--allow-new-key`: Let a reenroll move a device onto a new key, with the binding's password as the only proof. By default a reenroll keeps the certificate's key, which its CSR proves
- `--proxy-only`: Take enrolments and reenrolls only through a TLS proxy the CA trusts (a binding turns this on by itself at its first request through one)
- `--client-cert <CLIENT_CERT>`: Enrolling needs (`required`) or checks when presented (`optional`) a device certificate from --client-issuer, passed on by a TLS proxy the CA trusts [possible values: required, optional]
- `--client-issuer <CLIENT_ISSUER>`: A PEM file of the CA certificates that device certificate is from (an IDevID CA)

## roll secrets cas est proxy add

Trust a TLS proxy of yours that ends devices' mutual TLS: by default it signs each request with a secret, shown once; `--from` trusts its address instead (only with nothing in front of roll).

```text
roll secrets cas est proxy add [OPTIONS] <CA>
```

- `--label <LABEL>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--header <HEADER>`: How it passes the certificate: `pem` (Roll-EST-Client-Cert, nginx) or `xfcc` (Envoy) [default: pem] [possible values: pem, xfcc]
- `--from <ADDRESSES>`: Its address, one host each (no ranges): recognised by where it connects from, not a secret. Nothing else may connect to roll from it
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas est proxy rm

Stop trusting a proxy: its next request is refused.

```text
roll secrets cas est proxy rm [OPTIONS] <CA> <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas est ls

The CA's EST base URLs, bindings and TLS proxies.

```text
roll secrets cas est ls [OPTIONS] <CA>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas est set

Change a binding: whether a reenroll may move a device onto a new key, and whether it takes requests only through a TLS proxy the CA trusts.

```text
roll secrets cas est set [OPTIONS] <CA> <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--same-key`: A reenroll keeps the certificate's key (its CSR's signature proves the device holds it)
- `--allow-new-key`: A reenroll may move onto a new key, with the binding's password as the only proof where it isn't proxy-only
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--proxy-only`: Take enrolments and reenrolls only through a TLS proxy the CA trusts
- `--allow-direct`: No longer proxy-only: a request straight to roll, with the binding's password, works again

## roll secrets cas est rm

Revoke a binding: its next request is refused.

```text
roll secrets cas est rm [OPTIONS] <CA> <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets cas rm

```text
roll secrets cas rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets public-certs ls

Each one's names, status, end, next renewal and the renewal caps.

```text
roll secrets public-certs ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets public-certs add

Register a certificate for these names; roll orders it in the background (minutes) and renews it.

```text
roll secrets public-certs add [OPTIONS] --domain <NAME> --dns <DNS> <NAME>
```

- `--domain <NAME>`: A DNS name or a wildcard (*.example.com); repeatable
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--dns <DNS>`: [possible values: cloudflare, route53, rfc2136]
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--aws-role <ROLE>`: Route 53 as this project AWS role (`roll secrets aws-roles`) instead of an access key
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--server <HOST:PORT>`: RFC 2136: the DNS server that takes the updates (the zone's primary), HOST[:PORT]
- `--zone <ZONE>`: RFC 2136: the zone every name is in
- `--tsig-key <NAME>`: RFC 2136: the TSIG key's name, as the server has it
- `--tsig-algorithm <ALGORITHM>`: RFC 2136: hmac-sha256 (the default) or hmac-sha512 [possible values: hmac-sha256, hmac-sha512]
- `--ca <CA>`: letsencrypt (the default), letsencrypt-staging, zerossl, google, google-test, or a directory URL the operator allows [default: letsencrypt]
- `--eab-kid <EAB_KID>`: External Account Binding's key id (ZeroSSL and Google ask for one)
- `--rotate-days <ROTATE_DAYS>`: Days from issue to renewal (two thirds of the certificate's lifetime by default)

## roll secrets public-certs show

One certificate in full: CA, names, DNS provider, serials, dates, revocations, last error.

```text
roll secrets public-certs show [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets public-certs set

Change its name, names or renewal days, or replace its DNS credential (--credential, on stdin) or Route 53 role (--aws-role). New names or a new credential order at once.

```text
roll secrets public-certs set [OPTIONS] <ID>
```

- `--name <NAME>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--domain <NAME>`: Every name it should have (replaces them); repeatable
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--rotate-days <ROTATE_DAYS>`: Days from issue to renewal, or `default`
- `--credential`: Read a new DNS credential from stdin
- `--aws-role <ROLE>`
- `--server <HOST:PORT>`: RFC 2136: the DNS server that takes the updates (the zone's primary), HOST[:PORT]
- `--zone <ZONE>`: RFC 2136: the zone every name is in
- `--tsig-key <NAME>`: RFC 2136: the TSIG key's name, as the server has it
- `--tsig-algorithm <ALGORITHM>`: RFC 2136: hmac-sha256 (the default) or hmac-sha512 [possible values: hmac-sha256, hmac-sha512]

## roll secrets public-certs renew

Order a new certificate now (one an hour, three a week: each spends the CA's limit for the names); every linked key rotates once it's issued.

```text
roll secrets public-certs renew [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets public-certs revoke

Revoke the current certificate at the CA (a new one is ordered at once), or --previous, the one the last renewal replaced.

```text
roll secrets public-certs revoke [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--previous`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--reason <REASON>`: [possible values: unspecified, keyCompromise, affiliationChanged, superseded, cessationOfOperation]
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets public-certs rm

Remove a registration no key links to (its certificates stay valid until they end).

```text
roll secrets public-certs rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets ssh-cas ls

```text
roll secrets ssh-cas ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets ssh-cas add

Make an SSH CA that signs for these logins (user certificates) and/or the hosts under these domains (host certificates).

```text
roll secrets ssh-cas add [OPTIONS] <NAME>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--principal <PRINCIPALS>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--max-hours <MAX_HOURS>`: The longest a certificate lives (hours, 168 at most; 24 by default)
- `--host-domain <HOST_DOMAINS>`: A DNS domain whose hosts it signs host keys for (repeatable)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--max-host-days <MAX_HOST_DAYS>`: The longest a host certificate lives (days, 397 at most; 90 by default)
- `--environment <ENVIRONMENTS>`: An environment it links in, linked by whoever may reveal and write there (repeatable). None: any, linked by whoever may reveal and write the whole project
- `--source-address <SOURCE_ADDRESS>`: An address every user certificate it signs logs in from (a CIDR; repeatable): links and sign-user get these, or narrow them
- `--force-command <FORCE_COMMAND>`: The one command every user certificate it signs runs

## roll secrets ssh-cas key

Print an SSH CA's public key, for servers' TrustedUserCAKeys.

```text
roll secrets ssh-cas key [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets ssh-cas sign-host

Sign a server's host key (its .pub file, or stdin) for its names; prints the certificate for sshd's HostCertificate.

```text
roll secrets ssh-cas sign-host [OPTIONS] --host <HOSTS> <ID> [PUBLIC_KEY]
```

- `[PUBLIC_KEY]`: [default: -]
- `--host <HOSTS>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--days <DAYS>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets ssh-cas known-hosts

Print the known_hosts line that trusts the hosts an SSH CA signs.

```text
roll secrets ssh-cas known-hosts [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets ssh-cas sign-user

Certify your own key (its .pub file) for logins; prints the certificate (save it as <key>-cert.pub next to the key, and ssh uses it). `roll ssh --key` does this per session.

```text
roll secrets ssh-cas sign-user [OPTIONS] --principal <PRINCIPALS> <ID> <PUBLIC_KEY>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--principal <PRINCIPALS>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--ttl-minutes <TTL_MINUTES>`
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--source-address <SOURCE_ADDRESS>`: Only from these addresses (CIDRs; repeat it): the certificate's source-address option
- `--force-command <FORCE_COMMAND>`: The one command it runs: the certificate's force-command option

## roll secrets ssh-cas rm

```text
roll secrets ssh-cas rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit ls

```text
roll secrets transit ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit add

```text
roll secrets transit add [OPTIONS] <NAME>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--type <KEY_TYPE>`: aes256-gcm96 (the default: encrypts, signs Ed25519, HMACs), rsa-2048, rsa-3072, rsa-4096 (sign RS256/PS256, encrypt with OAEP) or ecdsa-p256 (signs ES256)
- `--auto-rotate <AUTO_ROTATE>`: Rotate it on a schedule: 24h, 30d… (an hour at least)
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit rotate

A new version that encryptions use from now on.

```text
roll secrets transit rotate [OPTIONS] <NAME>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit auto-rotate

Rotate a key on a schedule (24h, 30d…; an hour at least), or `off`.

```text
roll secrets transit auto-rotate [OPTIONS] <NAME> <PERIOD>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit encrypt

Encrypt stdin (any bytes); prints the ciphertext.

```text
roll secrets transit encrypt [OPTIONS] <NAME>
```

- `--context <CONTEXT>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit decrypt

Decrypt the ciphertext on stdin; writes the plaintext's bytes to stdout.

```text
roll secrets transit decrypt [OPTIONS] <NAME>
```

- `--context <CONTEXT>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit import

Bring a key from outside: 32 bytes, base64, on stdin (from Vault: `vault read transit/export/encryption-key/NAME/<n>`, with --vault-version <n>, so Vault's own ciphertexts decrypt and rewrap). Makes the key, or adds it as its newest version (only to a key every version of which was brought).

```text
roll secrets transit import [OPTIONS] <NAME>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--vault-version <VAULT_VERSION>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit sign

Sign stdin (any bytes) with the key's newest version (Ed25519, RSA or ECDSA, by its type); prints the signature.

```text
roll secrets transit sign [OPTIONS] <NAME>
```

- `--hash <HASH_ALGORITHM>`: sha2-256 (default), sha2-384 or sha2-512 (RSA)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--signature-algorithm <SIGNATURE_ALGORITHM>`: pss (default) or pkcs1v15 (RSA)
- `--marshaling <MARSHALING_ALGORITHM>`: asn1 (default) or jws: r ‖ s, as a JWS carries it (ECDSA)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit verify

Check a signature of stdin; fails when it doesn't match.

```text
roll secrets transit verify [OPTIONS] <NAME> <SIGNATURE>
```

- `--hash <HASH_ALGORITHM>`: sha2-256 (default), sha2-384 or sha2-512 (RSA)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--signature-algorithm <SIGNATURE_ALGORITHM>`: pss (default) or pkcs1v15 (RSA)
- `--marshaling <MARSHALING_ALGORITHM>`: asn1 (default) or jws: r ‖ s, as a JWS carries it (ECDSA)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit hmac

HMAC-SHA256 of stdin; the same input always gives the same HMAC (a blind index).

```text
roll secrets transit hmac [OPTIONS] <NAME>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit hmac-verify

Check an HMAC of stdin; fails when it doesn't match.

```text
roll secrets transit hmac-verify [OPTIONS] <NAME> <HMAC>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit rewrap

Re-encrypt ciphertexts (one per line on stdin: `roll:v…`, or Vault's `vault:v…` under a key brought from Vault) under the key's newest version; prints one per line, in order. The plaintext never leaves roll. A line that doesn't open prints empty, says why on stderr, and the command fails at the end.

```text
roll secrets transit rewrap [OPTIONS] <NAME>
```

- `--context <CONTEXT>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit datakey

A fresh 256-bit data key, for encrypting large data locally: its ciphertext on stdout (keep it beside the data; `decrypt` gives the key back), the key itself (base64) in --key-file, made readable only by you and never overwritten. --json prints both instead.

```text
roll secrets transit datakey [OPTIONS] <NAME>
```

- `--key-file <KEY_FILE>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--context <CONTEXT>`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit retire

Stop versions before --min-version decrypting and checking signatures (rewrap what you keep first); a lower one brings them back.

```text
roll secrets transit retire [OPTIONS] --min-version <MIN_VERSION> <NAME>
```

- `--min-version <MIN_VERSION>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit public

The key's public signing keys, one per version (PEM; --json: raw, PEM and JWK).

```text
roll secrets transit public [OPTIONS] <NAME>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets transit rm

Delete a key for good (what it encrypted can't be decrypted again).

```text
roll secrets transit rm [OPTIONS] --confirm <CONFIRM> <NAME>
```

- `--confirm <CONFIRM>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets totp

Print a TOTP key's current one-time code and the seconds it has left; `totp verify KEY` checks a code from stdin against it instead.

```text
roll secrets totp [OPTIONS] [KEY]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--wait`: When fewer than 5 seconds are left, wait for the next code
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets totp verify

Check a one-time code (read from stdin, never an argument) against a TOTP key's seed, without seeing the seed: exits 1 unless it's valid. Needs write on the key; a code is accepted once, and wrong ones lock the key for 15 minutes after five.

```text
roll secrets totp verify [OPTIONS] <KEY>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets syncs ls

```text
roll secrets syncs ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets syncs add

Add a sync of this environment and folder: `add github --target repo=acme/web`.

```text
roll secrets syncs add [OPTIONS] <KIND>
```

- `<KIND>`: The kind: github, gitlab, azure-devops, vercel, aws-secrets-manager, … (`syncs ls` lists them)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--target <NAME=VALUE>`: The target's fields as `name=value` (repeat), as `syncs ls` describes them
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--keys <KEYS>`: Only these keys (default: all of the folder's)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--prefix <PREFIX>`: Prepend this to every name at the target
- `--keep-removed`: Keep a key removed here at the target instead of deleting it there
- `--preview`: Only say what it would push (names), without adding it

## roll secrets syncs edit

Edit a sync's target and options, keeping its id (and so its subject a cloud's trust names): the whole definition, as `add` takes it. A URL shown by host only keeps the sync's own.

```text
roll secrets syncs edit [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--target <NAME=VALUE>`: The target's fields as `name=value` (repeat): every one, as `add` takes them
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--keys <KEYS>`
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--prefix <PREFIX>`
- `--keep-removed`

## roll secrets syncs run

Queue a push of every key now (the next pass, in seconds; `syncs ls` shows how it went).

```text
roll secrets syncs run [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets syncs rm

Delete a sync. What it pushed stays at the target, unless --remove (certificate syncs: deletes the certificate and private key there first, and keeps the sync if that fails).

```text
roll secrets syncs rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--remove`
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets sinks ls

```text
roll secrets sinks ls [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets sinks add

Stream the audit log to an HTTPS URL (its signing secret is printed once). `--format splunk`, `datadog` or `bearer` sends the SIEM's own format with its token, read from stdin.

```text
roll secrets sinks add [OPTIONS] <URL>
```

- `--from-start`: Send the rows the project already has first
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--format <FORMAT>`: roll (signed JSON, the default), splunk (HTTP Event Collector), datadog (Logs intake) or bearer (roll's JSON with Authorization: Bearer) [default: roll]
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets sinks rm

Stop a stream: it first takes the rows up to its own `sink.delete`, then goes.

```text
roll secrets sinks rm [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets sinks test

Send one test event, and say whether the endpoint took it.

```text
roll secrets sinks test [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets sinks pause

Hold a stream (after its own `sink.pause` row); `resume` sends what it held.

```text
roll secrets sinks pause [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets sinks resume

```text
roll secrets sinks resume [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets backup

Back the project up, sealed to a public key (`keygen`): every environment, folder, value, link, import, policy and required key, the registrations links name (CAs' keys among them), identities, syncs and settings. Written to stdout or --out.

```text
roll secrets backup [OPTIONS]
```

- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--to <TO>`: The recipient's public key (base64url: X25519, or P-256 from `keygen --p256`). It may start with `-`
- `--out <OUT>`: The file to write (only you can open it). An existing one is replaced only with `--force`, or when you say so at a terminal: it may be the last good backup
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--force`

## roll secrets backup verify

Open a backup with its secret key, here, and compare it with the project: counts, key names, values and certificates by fingerprint, registrations it doesn't hold. Writes nothing (the restore drill).

```text
roll secrets backup verify [OPTIONS] --key <KEY> [FILE]
```

- `[FILE]`: A backup file (`backup --out`, or one from the schedule's bucket)
- `--latest-from-bucket`: The newest scheduled backup, read from the project's bucket
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--key <KEY>`: The secret key file (`keygen`)
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets backup-schedule

Back the project up on a schedule into one of its roll buckets, sealed to `--to`: shows the schedule with no flags, sets it with `--bucket` and `--to`, stops it with `--off`.

```text
roll secrets backup-schedule [OPTIONS]
```

- `--bucket <BUCKET>`
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--to <TO>`: The recipient's public key (base64url: X25519, or P-256 from `keygen --p256`)
- `--every <EVERY>`: Hours between backups (default 24)
- `--path <PATH>`: The folder (default: this directory's, else /)
- `--keep <KEEP>`: How many to keep (default 30)
- `--off`

## roll secrets keygen

A key pair for backups: the secret key written to a file only you can read, the public key printed (give it to `backup --to`).

```text
roll secrets keygen [OPTIONS]
```

- `--out <OUT>`: Where the secret key goes (created 0600; never overwritten) [default: roll-secrets-backup.key]
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--p256`: A P-256 key (`roll-seal-v2-p256`), which a FIPS build of roll needs; X25519 otherwise.
- `--path <PATH>`: The folder (default: this directory's, else /)

## roll secrets restore

Load a backup into this project (which has no secrets yet), opened with the secret key.

```text
roll secrets restore [OPTIONS] --key <KEY> <FILE>
```

- `--key <KEY>`: The secret key file (`keygen`)
- `-p, --project <PROJECT>`: The workspace project: a name or a `prj_…` id
- `--dry-run`: Say what the restore would bring back and what stops it, writing nothing
- `-e, --env <ENV>`: The environment's slug (default: this directory's, else development)
- `--path <PATH>`: The folder (default: this directory's, else /)
