import { CircleCheck, Dices, EyeOff, FileSearch, RotateCcw, RotateCw, ShieldCheck, UserCheck } from "lucide-react";
import { useState } from "react";
import { Link } from "@/components/link";
import { needsApproval, secretsPolicyReport, type DismissReason, type Finding, type Guardrails, type Op, type SecretsApi, type SetSecret, type Written } from "@/lib/secrets-api";
import { decoyUse } from "@/lib/secrets-decoy";
import { generateValue } from "@/lib/secrets-generate";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../agents/ui/menu";
import { confirmAction } from "../confirm-dialog";
import { secretsHref, useSecrets } from "./secrets-page";
import { ago, card, errorText, ErrorNote, ghost, Section, sized, useLoad } from "./ui";
import { ISSUE_TITLE } from "@/lib/secrets-issues";

const ISSUES: { issue: Finding["issue"]; what: string; serious: boolean }[] = [
  { issue: "leaked", what: "Values found where they shouldn't be: in a repository, in text someone reported published, in a push let through with break glass. Rotate a managed key here; for any other, revoke it where it was issued and set a new value. Each clears once the key's value changes. Dismiss one that's revoked elsewhere or a false positive.", serious: true },
  { issue: "resource_leaked", what: "The own password of a database this project has was found in public, or in a repository. Reset it on the database's page: this clears once the password is another.", serious: true },
  { issue: "decoy_used", what: "Someone used a decoy key's credential (its token or database login): they found it where it was planted. Cut off whatever could reach that place, rotate the real credentials beside it, then delete the decoy and plant a new one.", serious: true },
  { issue: "production_unprotected", what: "Checks, sandboxes and untrusted previews may read production, and no change there needs approval. New projects start with it protected; this one was made before. Protecting it keeps writes direct for whoever may write (no approvals until you ask for them) and keeps everything else out.", serious: true },
  { issue: "backup_left", what: "Someone who may no longer back this project up took a backup that carried registrations' keys: they can restore those anywhere. Re-issue each CA it held and rotate each credential.", serious: true },
  { issue: "off_policy", what: "Floors roll secrets' policy sets for every project (Guardrails), which this project was made or set below. Nothing changes them for you; a write that stays below a floor is refused, so raise each to the floor or above.", serious: true },
  { issue: "identity_refused", what: "Workload identities saved before roll's rules refused what they trust, such as a subject any tenant of a shared issuer (GitHub, Google) could log in as: roll refuses their logins. Make each again with a subject that names one repo or account, then delete the old one.", serious: true },
  { issue: "backup_failing", what: "The project's scheduled backup failed its last run, so the newest backup in its bucket is older than it should be: its maker may no longer back it up, its bucket left the project, or it grew past what a restore takes. Fix what the detail says; it clears at the next good run.", serious: true },
  { issue: "sink_failing", what: "Audit streams whose deliveries have failed for over 30 minutes: the SIEM is missing this project's audit rows, which wait for it. Fix what the detail says (the endpoint, its token, the stream's maker), then send a test event from Settings' Streams; it clears at the next delivery that works.", serious: true },
  { issue: "expired", what: "Their values stopped working outside roll, or a SaaS rotator's own credential did: roll can't issue or revoke its keys.", serious: true },
  { issue: "rotation_failing", what: "Their scheduled rotation fails: the database, vendor or rotator refused or didn't answer. The old credential keeps working; roll tries again.", serious: true },
  { issue: "link_lapsed", what: "Links to a database, bucket, stream, queue or search cluster whose writer may no longer read that resource's credentials: they left the project, were narrowed, or their token ended. They read and issue nothing, and their managed credentials aren't rotated, until someone who may links each again.", serious: true },
  { issue: "revoke_failing", what: "Credentials roll retired or that expired but couldn't revoke yet, and public certificates the CA hasn't revoked yet: they still work until it can. roll keeps trying.", serious: true },
  { issue: "missing", what: "Required keys an environment doesn't define.", serious: true },
  { issue: "exposed", what: "A protected environment's value, also set where more people and less vetted code read it, or a public certificate whose private key is also linked there.", serious: true },
  { issue: "public", what: "Server credentials under a name a framework puts in the JavaScript it sends to every visitor (NEXT_PUBLIC_, VITE_, PUBLIC_…): rename the key, or keep the value on the server.", serious: true },
  { issue: "weak", what: "Credentials easy to guess: New value replaces one with 48 random characters.", serious: false },
  { issue: "public_repo_no_leak_rotation", what: "Repositories this project stands for that anyone may read (on roll code, or the GitHub repository it mirrors), while leaked keys aren't rotated: a value pushed there is world-readable at once, and roll only reports it. Turn on Rotate a leaked managed key at once in Settings' Leaked keys (roll secrets leaks managed).", serious: false },
  { issue: "unplaced", what: "Keys bound to hosts without naming the header or query parameter that carries them: a placeholder may ride in any header, one the host might echo back, and untrusted code's doesn't swap. Bind each again (Authorization: Bearer {} by default).", serious: false },
  { issue: "kubernetes_unscoped", what: "Kubernetes clusters registered before namespace allowlists: anyone who may link a key in any folder can mint tokens in any namespace there, or make cluster-wide roles. Set the namespaces each allows in Credentials' Kubernetes clusters (roll secrets kubernetes-clusters set).", serious: false },
  { issue: "operator_made", what: "What acts later and was made as the operator account (an admin's session before roll recorded the person, or the deployment's own token): syncs, workload identities, shared folders, open secret requests and share links, gateways, ACME bindings, placeholders, audit streams, CAs and other registrations, backup schedules, approval notice URLs and host bindings. They'd keep acting after that admin is demoted or can't sign in. Adopt one to bind it to you, or make it again from your session, or remove it.", serious: false },
  { issue: "sync_stopped", what: "Syncs whose maker may no longer push them: they left, or may no longer make the sync (an admin made developer). Their targets keep what they had. Someone who may makes each sync again.", serious: true },
  { issue: "sync_holds_sensitive", what: "Keys tagged sensitive after a sync pushed them: the sync never pushes or deletes them now, so the platform still holds their last value in plain text. Delete each there, and rotate the key if its value matters.", serious: true },
  { issue: "syncs_faked", what: "This server sends every sync to a local fake (ROLL_SECRETS_SYNC_FAKE), for local development: nothing reaches GitHub, Vercel, Cloudflare or the other platforms. Unset it to sync for real.", serious: true },
  { issue: "stored_cloud_key", what: "Syncs that sign in to AWS, Google or Azure with a key stored here, when they could sign in without one: the project's AWS role, or roll's issuer through workload identity federation or a federated credential. The key works, but it can leak, expire and needs rotating. Make each sync again without it, then delete the key.", serious: false },
  { issue: "identity_any_ref", what: "GitHub Actions and GitLab CI identities that name one repository but take any of its branches, tags and environments: a job on any branch anyone who may push there makes logs in. Narrow each subject to one ref or environment, or add a claim rule on ref, job_workflow_ref or environment.", serious: false },
  { issue: "ca_public_domain", what: "Private CAs made for a top-level or public domain (com, github.io, internal) before roll refused one: they can sign names under domains this project doesn't own for whoever trusts them. Make a CA for a domain of your own and move to it.", serious: false },
  { issue: "ca_key_unopened", what: "CAs whose older key doesn't open (a damaged row): they still sign with their current key, but the certificates the older key signed get no revocation answers. Renew the CA with a new key and reissue them.", serious: false },
  { issue: "identity_by_name", what: "GitHub Actions identities that trust a repository by its name only: if its owner is renamed or deleted, whoever registers the name next can log in. Add the claim repository_owner_id (the owner's numeric id) or repository_id to each identity's claims.", serious: false },
  { issue: "renewal_ended", what: "ACME and EST bindings that ended while certificates still renew with them: those can't renew any more, and run out. Enroll them again with a new binding, or revoke this one once nothing uses it.", serious: true },
  { issue: "renewal_ending", what: "ACME and EST bindings that end within 30 days while certificates still renew with them. Make a new binding and give it to what renews with the old one.", serious: false },
  { issue: "expiring", what: "Values that stop working outside roll within two weeks, and SaaS rotators whose own credential does.", serious: false },
  { issue: "certificate_expiring", what: "Certificates a CA here signed for a CSR that end within two weeks: nothing renews them but whoever asked. Sign a new CSR.", serious: false },
  { issue: "stale", what: "Unchanged for longer than their environment allows.", serious: false },
  { issue: "unread", what: "Nobody revealed, exported, resolved or synced them in 90 days: still needed?", serious: false },
  { issue: "unreferenced", what: "No repository on this project's canvas mentions them (roll code's search): still needed?", serious: false },
];

/** Why a finding isn't to fix, as Dismiss offers it (GitHub secret scanning's reasons). */
const REASONS: { reason: DismissReason; label: string }[] = [
  { reason: "revoked", label: "Revoked where it was issued" },
  { reason: "false_positive", label: "False positive" },
  { reason: "used_in_tests", label: "Used in tests" },
  { reason: "wont_fix", label: "Won't fix" },
];
const reasonLabel = (r: DismissReason) => REASONS.find((x) => x.reason === r)?.label ?? r;

/** A SaaS rotator's own credential ending (`expired`/`expiring` with no environment): named, not a key to open or date. */
/** A registration's own finding (no environment): a SaaS rotator's credential, a public certificate's revocation. */
const registration = (f: Finding) => (f.issue === "expired" || f.issue === "expiring" || f.issue === "revoke_failing") && !f.environment;
/** An encryption key's scheduled rotation, failing: named by the key, no folder. */
const encryptionKey = (f: Finding) => f.issue === "rotation_failing" && !f.environment;

/** Everything insights flag, in every environment at once, worst first (docs/secrets.md, "Health"). */
export function HealthView() {
  const { api, project, standard, reloadEnvs, required } = useSecrets();
  const [code, setCode] = useState(false);
  // A new value, as the key's password policy asks if it has one.
  const fresh = (f: Finding) => generateValue(48, required.find((r) => r.key === f.key && r.path === f.path)?.password);
  const base = useLoad(() => api.health(), [api]);
  // The code check apart: refused (it needs code read on every repository), the rest still shows.
  const coded = useLoad(() => (code ? api.health(true) : Promise.resolve(null)), [api, code]);
  const found = { data: coded.data ?? base.data, error: base.error, loading: code && coded.loading, reload: () => (base.reload(), code && coded.reload()) };
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  // Something done to one finding (rotate, dismiss, reopen), then the list again.
  const act = async (f: Finding, run: () => Promise<unknown>, done: string) => {
    setError(null);
    setBusy(rowKey(f));
    try {
      await run();
      setNote(done);
      found.reload();
      reloadEnvs();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(null);
    }
  };
  // A fix's outcome, here instead of every finding computed again: the fixed ones go, and the same
  // keys' other findings carry their new version (none when it isn't known, so no stale check).
  const settle = (fixed: Finding[], versions: Map<string, number | undefined>) => {
    const gone = new Set(fixed.map(rowKey));
    const update = (list: Finding[] | null) => list?.filter((x) => !gone.has(rowKey(x))).map((x) => (versions.has(keyOf(x)) ? { ...x, version: versions.get(keyOf(x)) } : x));
    const b = update(base.data);
    if (b) base.set(b);
    const c = update(coded.data);
    if (c) coded.set(c);
  };
  const fix = async (f: Finding, body: SetSecret, what: string) => {
    setError(null);
    try {
      const written = await write(api, f, { ...body, if_version: f.version }, what);
      setNote(written === "asked" ? `${f.key} in ${f.environment}: a change request is open (the environment is protected)` : `${f.key} in ${f.environment}: ${what}`);
      if (written !== "asked") settle([f], new Map([[keyOf(f), written.secret?.version]]));
      reloadEnvs();
    } catch (e) {
      setError(errorText(e));
    }
  };
  const name = (slug: string) => standard.find((e) => e.slug === slug)?.name ?? slug;
  // As a new project's: protected, no approvals, so writes stay direct for whoever may write.
  const protect = async (env: string) => {
    setError(null);
    try {
      await api.policy(env, { protected: true, approvals: 0 });
      setNote(`${name(env)} is protected: checks, sandboxes, untrusted previews and developers who don't name it are out`);
      found.reload();
      reloadEnvs();
    } catch (e) {
      setError(errorText(e));
    }
  };
  // Every weak key of one environment, a new random value each: one change, or one request.
  const fixAll = async (env: string, rows: Finding[]) => {
    setError(null);
    const ops: Op[] = rows.map((f) => ({ op: "set", key: f.key, path: f.path, value: fresh(f), if_version: f.version }));
    const message = `new random values for ${rows.length} weak ${rows.length === 1 ? "key" : "keys"} (from Health)`;
    try {
      try {
        await api.batch(env, { path: "/", message, ops });
        setNote(`${name(env)}: ${rows.length} weak ${rows.length === 1 ? "key has" : "keys have"} new values`);
        settle(rows, new Map(rows.map((f) => [keyOf(f), undefined])));
      } catch (e) {
        if (!needsApproval(e)) throw e;
        await api.openRequest(env, { path: "/", message, ops });
        setNote(`${name(env)}: a change request is open for ${rows.length} new ${rows.length === 1 ? "value" : "values"} (the environment is protected)`);
      }
      reloadEnvs();
    } catch (e) {
      setError(errorText(e));
    }
  };
  if (found.error) return <ErrorNote error={found.error} className="m-4" />;
  if (!found.data) return null;
  return (
    <div className="mx-auto max-w-4xl space-y-6 px-4 py-5">
      <div className="flex items-center justify-end">
        <button className={ghost} onClick={() => setCode(true)} disabled={code} title="Search the repositories on this project's canvas for each key (roll code's index)">
          <FileSearch className="size-3.5" /> {code ? (found.loading ? "Checking the code…" : "Code checked") : "Check the code"}
        </button>
      </div>
      <ErrorNote error={error ?? coded.error} onDismiss={() => setError(null)} />
      {note && (
        <p className="fade-in flex items-center gap-2 text-[12px] text-muted" role="status">
          <CircleCheck className="size-3.5 text-ok" /> {note}
        </p>
      )}
      {found.data.length === 0 && (
        <p className="flex items-center gap-2 rounded-xl border border-dashed border-line-2 px-3 py-4 text-[12.5px] text-muted">
          <CircleCheck className="size-4 text-ok" /> Nothing to fix in {project.name}: no expired, missing, exposed, weak, expiring, stale or unread keys.
        </p>
      )}
      {ISSUES.map(({ issue, what, serious }) => {
        const title = ISSUE_TITLE[issue];
        // Dismissed ones last, dimmed: listed, not counted.
        const rows = found.data!.filter((f) => f.issue === issue).sort((a, b) => Number(!!a.dismissed) - Number(!!b.dismissed));
        if (!rows.length) return null;
        const open = rows.filter((f) => !f.dismissed).length;
        return (
          <Section
            key={issue}
            title={
              <span className="flex items-center gap-2">
                <span className={serious && open ? "text-danger" : undefined}>{title}</span>
                <span className="grid h-4 min-w-4 place-items-center rounded-full bg-fg/[0.06] px-1 font-mono text-[10px] text-muted tabular-nums" title={open < rows.length ? `${open} open, ${rows.length - open} dismissed` : undefined}>
                  {open}
                </span>
              </span>
            }
          >
            <p className="mb-2 text-[11.5px] text-muted">{what}</p>
            {issue === "weak" && (
              <div className="mb-2 flex flex-wrap gap-1.5">
                {[...new Set(rows.map((f) => f.environment))].map((env) => {
                  const these = rows.filter((f) => f.environment === env);
                  return (
                    <button key={env} className={ghost} onClick={() => fixAll(env, these)} title="A random value for each, made here: one change, or one change request where protected">
                      <Dices className="size-3.5" /> New values for all {these.length} in {name(env)}
                    </button>
                  );
                })}
              </div>
            )}
            <div className={`${card} divide-y divide-line`}>
              {rows.map((f) => (
                <div key={rowKey(f)} className="flex flex-wrap items-center gap-x-3 gap-y-0.5 px-3 py-1.5 text-[12.5px]">
                  {f.issue === "syncs_faked" ? (
                    <span className="text-fg">Every sync</span>
                  ) : f.issue === "production_unprotected" || (f.issue === "off_policy" && !f.key) ? (
                    <span className="text-fg">{f.environment ? name(f.environment) : "Leaked keys"}</span>
                  ) : f.issue === "certificate_expiring" || f.issue === "renewal_ending" || f.issue === "renewal_ended" || f.issue === "resource_leaked" || f.issue === "kubernetes_unscoped" || f.issue === "operator_made" || f.issue === "sync_stopped" || f.issue === "sync_holds_sensitive" || f.issue === "identity_refused" || f.issue === "identity_by_name" || f.issue === "ca_public_domain" || f.issue === "ca_key_unopened" || f.issue === "identity_any_ref" || f.issue === "backup_failing" || f.issue === "sink_failing" || f.issue === "public_repo_no_leak_rotation" || f.issue === "stored_cloud_key" || f.issue === "off_policy" || f.issue === "backup_left" || registration(f) || encryptionKey(f) ? (
                    <span className="flex min-w-0 items-center gap-3">
                      <span className="font-mono text-fg">{f.key}</span>
                      <span className="text-subtle">{f.issue === "certificate_expiring" || f.issue === "renewal_ending" || f.issue === "renewal_ended" ? `CA ${f.path}` : f.issue === "kubernetes_unscoped" ? "Kubernetes cluster" : f.issue === "backup_failing" ? "backup bucket" : f.issue === "sink_failing" ? "audit stream" : encryptionKey(f) ? "encryption key" : registration(f) ? (f.issue === "revoke_failing" ? "public certificate" : "SaaS rotator") : f.environment ? `${name(f.environment)}${f.path === "/" ? "" : ` ${f.path}`}` : ""}</span>
                    </span>
                  ) : (
                    <Link href={secretsHref(project.id, { env: f.environment, path: f.path === "/" ? undefined : f.path, key: f.issue === "missing" ? undefined : f.key })} className="flex min-w-0 items-center gap-3 rounded transition-colors hover:text-accent">
                      <span className="font-mono text-fg">{f.key}</span>
                      <span className="text-subtle">
                        {name(f.environment)}
                        {f.path !== "/" && <span className="font-mono"> {f.path}</span>}
                      </span>
                    </Link>
                  )}
                  {f.owner && <span className="text-[11.5px] text-muted" title="Who supplies it (the required key's owner)">ask {f.owner}</span>}
                  {f.decoy ? (
                    <span className="ml-auto font-mono text-[11.5px] text-danger tabular-nums" title={f.detail}>
                      {decoyUse(f.decoy, ago)}
                    </span>
                  ) : (
                    <span className={`ml-auto text-[11.5px] ${serious && !f.dismissed ? "text-danger" : "text-muted"}`}>{f.detail}</span>
                  )}
                  {f.dismissed && (
                    <span className="w-full text-right text-[11px] text-subtle" title={f.dismissed.comment || undefined}>
                      dismissed: {reasonLabel(f.dismissed.reason).toLowerCase()}
                      {f.dismissed.comment ? ` (${f.dismissed.comment})` : ""} · {f.dismissed.by} · {ago(f.dismissed.at)}
                    </span>
                  )}
                  {f.issue === "leaked" && f.leak?.rotatable && !f.dismissed && (
                    <button className={`${ghost} h-6`} disabled={!!busy} onClick={async () => {
                        // As a secret's own Rotate asks (env-view.tsx): the old value stops working.
                        if (!(await confirmAction(`Rotate ${f.key} in ${name(f.environment)}? roll issues a new value; the leaked one stops working (a managed credential's after its grace period, so running services can read the new one).`, { action: "Rotate", danger: true }))) return;
                        void act(f, () => api.rotate(f.environment, f.key, f.path), `${f.key} in ${name(f.environment)}: rotated (a change request where it needs approvals); the leak clears with the old value`);
                      }} title="Issue a new credential now; the leaked one is revoked">
                      <RotateCw className={`size-3.5 ${busy === rowKey(f) ? "motion-safe:animate-spin" : ""}`} /> Rotate…
                    </button>
                  )}
                  {f.adopt && !f.dismissed && (
                    <button
                      className={`${ghost} h-6`}
                      disabled={!!busy}
                      onClick={async () => {
                        if (!(await confirmAction(`Adopt ${f.key}? From now on it acts as you, and only while you may: it stops if you're demoted or leave.`, { action: "Adopt" }))) return;
                        void act(f, () => api.adopt(f.adopt!, f.key), `${f.key}: adopted, it acts as you from now on`);
                      }}
                      title="Make it yours: it acts only while you may (a standing admin's, audited)"
                    >
                      <UserCheck className="size-3.5" /> Adopt…
                    </button>
                  )}
                  {f.issue === "weak" && (
                    <button className={`${ghost} h-6`} onClick={() => fix(f, { value: fresh(f) }, "a new random value")} title="48 random letters and digits (or what the key's password policy asks), made here; a change request where the environment is protected">
                      <Dices className="size-3.5" /> New value
                    </button>
                  )}
                  {f.issue === "production_unprotected" && (
                    <button className={`${ghost} h-6`} onClick={() => void protect(f.environment)} title="Protect it with no approvals, as new projects start: writes stay direct for whoever may write">
                      <ShieldCheck className="size-3.5" /> Protect {name(f.environment).toLowerCase()}
                    </button>
                  )}
                  {(f.issue === "expired" || f.issue === "expiring") && !registration(f) && <NewDate onSet={(at) => fix(f, { expires_at: at }, "dated again")} />}
                  {f.dismissed ? (
                    <button className={`${ghost} h-6`} disabled={!!busy} onClick={() => void act(f, () => api.reopenFinding(f), `${f.key}: ${title.toLowerCase()} counts again`)} title="Take the dismissal back: it counts again">
                      <RotateCcw className="size-3.5" /> Reopen
                    </button>
                  ) : (
                    <Menu>
                      <MenuTrigger className={`${ghost} h-6`} disabled={!!busy} title="It isn't to fix: say why (audited). It stays here, dimmed, and stops counting.">
                        <EyeOff className="size-3.5" /> Dismiss
                      </MenuTrigger>
                      <MenuPopup align="end" className="w-56">
                        {REASONS.filter((r) => f.issue === "leaked" || r.reason !== "revoked").map((r) => (
                          <MenuItem key={r.reason} onClick={() => void act(f, () => api.dismissFinding(f, r.reason), `${f.key}: dismissed (${r.label.toLowerCase()})`)}>
                            {r.label}
                          </MenuItem>
                        ))}
                      </MenuPopup>
                    </Menu>
                  )}
                </div>
              ))}
            </div>
          </Section>
        );
      })}
      <Rotations />
      <GuardrailsView />
    </div>
  );
}

/** A finding's identity on the page (one key can have several issues). */
const rowKey = (f: Finding) => `${f.issue}/${f.environment}/${f.path}/${f.key}`;

/** roll secrets' policy as plain lines, `[]` when it sets no floor. */
function guardrailLines(g: Guardrails): string[] {
  const lines: string[] = [];
  const n = g.production_approvals;
  if (n !== null) lines.push(`Production stays protected with at least ${n} ${n === 1 ? "approval" : "approvals"}`);
  if (g.leaks_rotate === "managed") lines.push("A leaked managed key rotates at once (leaks.rotate stays managed)");
  if (g.sync_kinds) lines.push(`Syncs only of these kinds: ${g.sync_kinds.length ? g.sync_kinds.join(", ") : "none"}`);
  if (g.no_stored_cloud_keys) lines.push("No sync stores a cloud key for AWS, Google or Azure");
  if (g.max_token_days !== null) lines.push(`Tokens with a secrets rule live at most ${g.max_token_days} ${g.max_token_days === 1 ? "day" : "days"}`);
  if (g.no_breakglass) lines.push("No push goes past a pre-receive hook (no break glass)");
  if (g.step_up_protected) lines.push("Every protected environment asks for a recent sign-in (step-up)");
  return lines;
}

/** The policy, read-only, for the operator and admin accounts (anyone else's GET is a 403: nothing shows), with every exception to it across projects. */
function GuardrailsView() {
  const report = useLoad(() => secretsPolicyReport().catch(() => null), []);
  const lines = report.data ? guardrailLines(report.data.policy) : [];
  if (!report.data || !lines.length) return null;
  const { projects, grants } = report.data;
  const row = "flex items-baseline gap-2 px-3 py-1.5 text-[12.5px]";
  return (
    <Section title="Guardrails">
      <p className="mb-2 text-[11.5px] text-muted">roll secrets' policy for every project: each may tighten these floors, never go below them. Set with roll secrets policy set.</p>
      <div className={`${card} divide-y divide-line`}>
        {lines.map((l) => (
          <p key={l} className="flex items-center gap-2 px-3 py-1.5 text-[12.5px] text-fg">
            <ShieldCheck className="size-3.5 text-muted" /> {l}
          </p>
        ))}
      </div>
      {(projects.length > 0 || grants.length > 0) && (
        <>
          <p className="mt-3 mb-2 text-[11.5px] text-muted">Below the policy: made before it, nothing was rewritten. The next change to each must meet it.</p>
          <div className={`${card} divide-y divide-line`}>
            {projects.flatMap((p) =>
              p.findings.map((f, i) => (
                <p key={`${p.project}:${i}`} className={row}>
                  <Link href={secretsHref(p.project, { view: "health" })} className="shrink-0 text-fg hover:underline">{p.project_name}</Link>
                  <span className="text-muted">{f.detail}</span>
                </p>
              )),
            )}
            {grants.map((g) => (
              <p key={g.id} className={row}>
                <span className="shrink-0 text-fg">{g.name}</span>
                <span className="text-muted">
                  {g.kind === "oauth" ? "connection" : "token"} of {g.user ?? "the operator"} with a secrets rule, {g.expires_at === null ? "never expires" : `expires ${new Date(g.expires_at).toISOString().slice(0, 10)}`}
                </span>
              </p>
            ))}
          </div>
        </>
      )}
    </Section>
  );
}

/** Every managed credential: when it rotates, when it's next due, why its last rotation failed. */
function Rotations() {
  const { api, standard } = useSecrets();
  const envName = (slug: string) => standard.find((e) => e.slug === slug)?.name ?? slug;
  const list = useLoad(() => api.rotations(), [api]);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  if (!list.data?.length) return null;
  const day = (ms: number) => new Date(ms).toISOString().slice(0, 10);
  const rotate = async (r: (typeof list.data)[number]) => {
    const id = `${r.environment}:${r.path}:${r.keys[0]}`;
    setBusy(id);
    setError(null);
    try {
      await api.rotate(r.environment, r.keys[0], r.path);
      list.reload();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(null);
    }
  };
  return (
    <Section title="Managed credentials">
      <p className="mb-2 text-[11.5px] text-muted">Credentials roll issues and rotates. A rotation keeps the old one working for its grace period; one that fails is retried, and the reason shows here.</p>
      <ErrorNote error={error ?? list.error} onDismiss={error ? () => setError(null) : undefined} className="mb-2" />
      <div className={`${card} divide-y divide-line`}>
        {list.data.map((r) => {
          const id = `${r.environment}:${r.path}:${r.keys[0]}`;
          return (
            <div key={`${r.environment}:${r.path}:${r.keys.join(",")}`} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
              <span className="rounded border border-line-2 px-1 text-[10.5px] text-subtle">{envName(r.environment)}</span>
              <span className="min-w-0 truncate font-mono text-[12px]">{r.keys.join(", ")}</span>
              <span className="text-[11.5px] text-muted">
                {r.name} · {r.kind}
              </span>
              <span className={`ml-auto text-[11.5px] ${r.last_error ? "text-danger" : "text-subtle"}`}>
                {r.last_error ? `rotation failing: ${r.last_error}` : r.rotate_days && r.next_due ? `every ${r.rotate_days} days${r.rotate_window ? ` in ${r.rotate_window} UTC` : ""} · next ${day(r.next_due)}` : "rotates by hand"}
              </span>
              <button className={`${ghost} h-6`} disabled={!!busy} onClick={() => void rotate(r)} title="Rotate now: a new credential; the old one works through its grace period">
                <RotateCw className={`size-3.5 ${busy === id ? "motion-safe:animate-spin" : ""}`} /> Rotate
              </button>
            </div>
          );
        })}
      </div>
    </Section>
  );
}

/**
 * Set one finding's key, checked against the version Health saw (`if_version`: a key someone
 * changed since isn't overwritten), or open a change request where the environment is protected
 * (`"asked"`).
 */
async function write(api: SecretsApi, f: Finding, body: SetSecret, what: string): Promise<Written | "asked"> {
  try {
    return await api.set(f.environment, f.key, { ...body, message: `${what} (from Health)` }, f.path);
  } catch (e) {
    if (!needsApproval(e)) throw e;
    await api.openRequest(f.environment, { path: f.path, message: `${what} (from Health)`, ops: [{ op: "set", key: f.key, ...body }] });
    return "asked";
  }
}

/** One stored key, whatever its findings. */
const keyOf = (f: Finding) => `${f.environment}\u0000${f.path}\u0000${f.key}`;

/** A new expiry date for a key whose value was renewed outside roll. */
function NewDate({ onSet }: { onSet: (at: number) => void }) {
  const [day, setDay] = useState("");
  return (
    <form
      className="flex items-center gap-1"
      onSubmit={(e) => {
        e.preventDefault();
        if (day) onSet(Date.parse(`${day}T00:00:00Z`));
      }}
    >
      <input type="date" value={day} onChange={(e) => setDay(e.target.value)} aria-label="New expiry date" className={`${sized} h-6 w-34 font-mono text-[11.5px]`} />
      <button type="submit" className={`${ghost} h-6`} disabled={!day}>
        Set
      </button>
    </form>
  );
}
