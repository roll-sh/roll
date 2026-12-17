import { ArrowDown, ArrowUp, Bell, GripVertical, KeyRound, Lock, Pencil, Plus, Trash2 } from "lucide-react";
import { useEffect, useId, useState } from "react";
import { ENV_SLUG, KEY_TYPES, LABEL_PART, SECRET_KEY, secretsHealth, type Environment, type EnvironmentBreak, type EnvironmentDeletion, type KeyType, type PasswordClass, type Required } from "@/lib/secrets-api";
import { Picker, type PickerOption } from "../agents/ui/picker";
import { actorOptions, usePeople } from "./people";
import { Streams } from "./audit";
import { LastingAccessList } from "./lasting-access";
import { Select } from "../agents/ui/select";
import { Dialog } from "../agents/ui/dialog";
import { Switch } from "../agents/ui/switch";
import { useSecrets } from "./secrets-page";
import { ago, button, card, dangerButton, ErrorNote, errorText, field, sized, ghost, iconButton, label, primary, Section, until, useLoad } from "./ui";
import { enterSubmits } from "@/components/ui";
import { confirmAction } from "@/components/confirm-dialog";

/**
 * The project's environments: add, rename (references to the slug are rewritten), reorder (the
 * overview's columns and the promotion order), protect with approvals, delete; and the preview
 * environments, which inherit from a base and expire.
 */
export function EnvironmentsView() {
  const { api, standard, previews, reloadEnvs, project } = useSecrets();
  const [error, setError] = useState<string | null>(null);
  const [order, setOrder] = useState<string[] | null>(null);
  const [drag, setDrag] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<Environment | null>(null);
  const slugs = order ?? standard.map((e) => e.slug);
  const bySlug = new Map(standard.map((e) => [e.slug, e]));
  const rows = slugs.map((s) => bySlug.get(s)).filter((e): e is Environment => !!e);

  const act = (p: Promise<unknown>) =>
    p.then(
      () => {
        setError(null);
        reloadEnvs();
      },
      (e) => setError(errorText(e)),
    );
  const saveOrder = (next: string[]) => {
    setOrder(next);
    api.order(next).then(
      () => {
        reloadEnvs();
        setOrder(null);
      },
      (e) => {
        setOrder(null);
        setError(errorText(e));
      },
    );
  };
  const move = (slug: string, by: number) => {
    const i = slugs.indexOf(slug);
    const j = i + by;
    if (j < 0 || j >= slugs.length) return;
    const next = [...slugs];
    [next[i], next[j]] = [next[j], next[i]];
    saveOrder(next);
  };

  return (
    <div className="mx-auto max-w-4xl space-y-8 px-4 py-5">
      <ErrorNote error={error} onDismiss={() => setError(null)} />
      <Section title="Environments" aside={<span className="text-[11.5px] text-subtle">The order is the overview's columns and the way promotions go.</span>}>
        <div className={`${card} divide-y divide-line`}>
          {rows.map((e, i) => (
            <div
              key={e.slug}
              draggable
              onDragStart={(ev) => {
                setDrag(e.slug);
                ev.dataTransfer.effectAllowed = "move";
              }}
              onDragOver={(ev) => {
                if (!drag || drag === e.slug) return;
                ev.preventDefault();
                const next = slugs.filter((s) => s !== drag);
                next.splice(next.indexOf(e.slug) + (slugs.indexOf(drag) < i ? 1 : 0), 0, drag);
                setOrder(next);
              }}
              onDragEnd={() => {
                if (drag && order) saveOrder(order);
                setDrag(null);
              }}
              className={`transition-opacity ${drag === e.slug ? "opacity-50" : ""}`}
            >
              <EnvRow env={e} first={i === 0} last={i === rows.length - 1} onMove={(by) => move(e.slug, by)} onDelete={() => setDeleting(e)} onError={setError} />
            </div>
          ))}
        </div>
        <AddEnvironment onAdd={(slug, name) => act(api.createEnvironment({ slug, name: name || undefined }))} />
      </Section>

      <Previews previews={previews} onError={setError} onChanged={reloadEnvs} />

      <RequiredKeys onError={setError} />

      <Retention onError={setError} />
      <ValidityChecks onError={setError} />
      <LeakRotation onError={setError} />

      <Backup />

      <CustomerKey onError={setError} />

      <DeploymentKey />

      <div id="audit-streams">
        <Streams />
      </div>

      <DeleteEnvironment
        env={deleting}
        project={project.name}
        onClose={() => setDeleting(null)}
        onDelete={(e, confirm) =>
          api.deleteEnvironment(e.slug, confirm).then((done) => {
            setDeleting(null);
            reloadEnvs();
            if (done && "request" in done) setError(`Deleting ${e.slug} needs approval: change request ${done.request.id} deletes it once approved and applied.`);
          })
        }
      />
    </div>
  );
}

/** Approvers by role in the project (`role:<role>`, docs/members.md). */
const ROLE_APPROVERS: PickerOption[] = [
  { id: "role:admin", label: "Admins and owners", hint: "role:admin", group: "Roles" },
  { id: "role:owner", label: "Owners", hint: "role:owner", group: "Roles" },
];

function EnvRow({ env: e, first, last, onMove, onDelete, onError }: { env: Environment; first: boolean; last: boolean; onMove: (by: number) => void; onDelete: () => void; onError: (e: string) => void }) {
  const { api, reloadEnvs } = useSecrets();
  const [renaming, setRenaming] = useState(false);
  const [approvals, setApprovals] = useState(String(Math.max(1, e.approvals)));
  const [list, setApprovers] = useState<string[]>(e.approvers);
  const [ttl, setTtl] = useState(String(e.approval_ttl_days ?? 7));
  const [bypass, setBypass] = useState<string[]>(e.bypass ?? []);
  const { dir, me } = usePeople();
  const policy = (p: { protected: boolean; approvals?: number; approvers?: string[]; approval_ttl_days?: number; bypass?: string[] | null; step_up?: boolean; reveal_approval?: boolean }) =>
    api.policy(e.slug, p).then(reloadEnvs, (err) => onError(errorText(err)));
  const n = Number(approvals);
  const days = Number(ttl);
  const daysOk = Number.isInteger(days) && days >= 1 && days <= 30;
  const policyChanged =
    e.protected && (n !== Math.max(1, e.approvals) || list.join(",") !== e.approvers.join(",") || days !== (e.approval_ttl_days ?? 7) || bypass.join(",") !== (e.bypass ?? []).join(","));
  // Empty: the standing admins may apply without approval, as before a list.
  const save = () => policy({ protected: true, approvals: n, approvers: list, approval_ttl_days: days, bypass: bypass.length ? bypass : null });
  return (
    <div className="px-3 py-2.5">
      <div className="flex flex-wrap items-center gap-2">
        <GripVertical className="size-3.5 cursor-grab text-faint" aria-hidden />
        <span className="flex flex-col">
          <button className={`${iconButton} h-3.5`} disabled={first} onClick={() => onMove(-1)} aria-label={`Move ${e.name} up`}>
            <ArrowUp className="size-3.5" />
          </button>
          <button className={`${iconButton} h-3.5`} disabled={last} onClick={() => onMove(1)} aria-label={`Move ${e.name} down`}>
            <ArrowDown className="size-3.5" />
          </button>
        </span>
        <span className="min-w-0 flex-1 leading-tight">
          <span className="flex items-center gap-1.5 text-[13px] font-medium">
            {e.protected && <Lock className="size-3.5 text-muted" />}
            {e.name}
          </span>
          <span className="font-mono text-[11px] text-subtle">
            {e.slug} · {e.secrets} {e.secrets === 1 ? "secret" : "secrets"}
          </span>
        </span>
        <label
          className="flex items-center gap-2 text-[12px] text-muted"
          title={
            e.protected && e.approvals === 0
              ? "Protected: checks, sandboxes and previews never reach it; writes apply at once (it asks for no approvals)"
              : "Protected: checks, sandboxes and previews never reach it, and a write opens a change request that needs approval"
          }
        >
          Protected
          <Switch size="sm" checked={e.protected} onCheckedChange={(on) => policy({ protected: on, approvals: on ? Math.max(1, e.approvals) : undefined })} />
        </label>
        {e.protected && (
          <label className="flex items-center gap-2 text-[12px] text-muted" title="Revealing values, a backup, applying without approval, purging and deleting here need a sign-in or a confirmation in the last two hours (step-up)">
            Recent sign-in
            {/* The policy is replaced whole: keep its approvals and approvers. */}
            <Switch size="sm" checked={e.step_up} onCheckedChange={(on) => policy({ protected: true, approvals: e.approvals, approvers: e.approvers, step_up: on })} />
          </label>
        )}
        {e.protected && (
          <label className="flex items-center gap-2 text-[12px] text-muted" title="Each reveal a person makes here waits on another person's approval (a reveal request, in Requests); roll's runtimes never wait">
            Approved reveals
            <Switch size="sm" checked={e.reveal_approval} onCheckedChange={(on) => policy({ protected: true, approvals: e.approvals, approvers: e.approvers, reveal_approval: on })} />
          </label>
        )}
        <button className={iconButton} onClick={() => setRenaming((r) => !r)} aria-label={`Rename ${e.name}`} title="Rename">
          <Pencil className="size-3.5" />
        </button>
        <button className={iconButton} onClick={onDelete} aria-label={`Delete ${e.name}`} title="Delete">
          <Trash2 className="size-3.5" />
        </button>
      </div>
      {e.protected && <Notify env={e} onError={onError} />}
      {e.protected && <LastingAccessList env={e} />}
      {e.protected && (
        <div
          className="mt-2 flex flex-wrap items-end gap-2 pl-12"
          onKeyDown={enterSubmits(policyChanged && Number.isInteger(n) && n >= 1 && daysOk, save)}
        >
          <label>
            <span className={label}>Approvals</span>
            <input value={approvals} onChange={(ev) => setApprovals(ev.target.value)} inputMode="numeric" className={`${sized} h-7 w-16 font-mono`} />
          </label>
          <div className="min-w-48 flex-1">
            <span className={label}>Approvers (empty: anyone with admin)</span>
            <Picker label="Approvers" placeholder="Anyone with admin" searchPlaceholder="A person, a role, a token…" multiple value={list} onChange={setApprovers} options={[...ROLE_APPROVERS, ...actorOptions(dir, me)]} custom />
          </div>
          <label title="An approval older than this doesn't count when the request is applied (1–30 days)">
            <span className={label}>Approvals last (days)</span>
            <input value={ttl} onChange={(ev) => setTtl(ev.target.value)} inputMode="numeric" className={`${sized} h-7 w-16 font-mono`} />
          </label>
          <div className="min-w-48 flex-1">
            <span className={label}>May apply without approval (empty: anyone with admin)</span>
            <Picker label="May apply without approval" placeholder="Anyone with admin" searchPlaceholder="A person or a role…" multiple value={bypass} onChange={setBypass} options={[...ROLE_APPROVERS, ...actorOptions(dir, me)]} custom />
          </div>
          <button className={button} disabled={!policyChanged || !Number.isInteger(n) || n < 1 || !daysOk} onClick={save}>
            Save policy
          </button>
        </div>
      )}
      <MaxAge env={e} onError={onError} />
      {renaming && <Rename env={e} onDone={() => setRenaming(false)} onError={onError} />}
    </div>
  );
}

/**
 * Where a protected environment announces new change requests: a Slack or Discord incoming webhook,
 * or any HTTPS URL. The server keeps the URL sealed and shows only its host (`notify`).
 */
function Notify({ env, onError }: { env: Environment; onError: (e: string) => void }) {
  const { api, reloadEnvs } = useSecrets();
  const [editing, setEditing] = useState(false);
  const [url, setUrl] = useState("");
  const [busy, setBusy] = useState(false);
  const ok = /^https:\/\/[^\s/]+/.test(url.trim());
  // The policy is replaced whole: keep its approvals and approvers.
  const save = async (notify_url: string | null) => {
    setBusy(true);
    try {
      await api.policy(env.slug, { protected: true, approvals: Math.max(1, env.approvals), approvers: env.approvers, notify_url });
      setEditing(false);
      setUrl("");
      reloadEnvs();
    } catch (e) {
      onError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="mt-2 pl-12 text-[11.5px] text-muted">
      {editing ? (
        <form
          className="flex flex-wrap items-center gap-1.5"
          onSubmit={(ev) => {
            ev.preventDefault();
            if (ok && !busy) void save(url.trim());
          }}
        >
          <Bell className="size-3.5 shrink-0" />
          <input
            autoFocus
            value={url}
            onChange={(ev) => setUrl(ev.target.value)}
            placeholder="https://hooks.slack.com/services/…"
            aria-label={`Notify on new change requests in ${env.name}`}
            spellCheck={false}
            autoComplete="off"
            className={`${sized} h-7 w-96 max-w-full font-mono text-[12px]`}
          />
          <button type="submit" className={button} disabled={!ok || busy}>
            {busy ? "Saving…" : "Save"}
          </button>
          <button type="button" className={ghost} onClick={() => (setEditing(false), setUrl(""))}>
            Cancel
          </button>
          <span className="basis-full pl-5 text-[11px] text-subtle">A Slack or Discord incoming webhook, or any HTTPS URL. It hears of new change requests, stale and expiring keys, and odd reads (a token from a new address, many values revealed in an hour): names, never values. roll keeps the URL sealed.</span>
        </form>
      ) : env.notify ? (
        <span className="flex flex-wrap items-center gap-1.5">
          <Bell className="size-3.5 text-accent" /> Change requests, reminders and read alerts go to <span className="font-mono text-soft">{env.notify}</span>
          <button className={`${ghost} h-6`} onClick={() => setEditing(true)}>
            Change
          </button>
          <button className={`${ghost} h-6`} disabled={busy} onClick={() => save(null)}>
            Stop notifying
          </button>
        </span>
      ) : (
        <button className={`${ghost} -ml-2 h-6`} onClick={() => setEditing(true)}>
          <Bell className="size-3.5" /> Notify on new change requests…
        </button>
      )}
    </div>
  );
}

/** How long old values stay readable: the sweeper destroys older versions' values after that (never a current one). */
const TYPE_LABEL: Record<KeyType, string> = { url: "URL", int: "integer", port: "port", bool: "boolean", json: "JSON", email: "email", totp: "TOTP seed" };

/** A password policy's classes, as the form offers them (other sets and symbols: the API and `roll secrets required add`). */
const CLASS_SETS: { value: string; label: string; classes: PasswordClass[] }[] = [
  { value: "letters-digits", label: "letters, digits", classes: ["lower", "upper", "digit"] },
  { value: "all", label: "letters, digits, symbols", classes: ["lower", "upper", "digit", "symbol"] },
  { value: "lower-digits", label: "lowercase, digits", classes: ["lower", "digit"] },
  { value: "digits", label: "digits", classes: ["digit"] },
];
const CLASS_SHORT: Record<PasswordClass, string> = { lower: "a-z", upper: "A-Z", digit: "0-9", symbol: "symbols" };

/** Keys every standard environment must set, each with what its value must be (typed keys). */
function RequiredKeys({ onError }: { onError: (e: string) => void }) {
  const { api, reloadEnvs, required, reloadRequired } = useSecrets();
  const lengthId = useId();
  const [adding, setAdding] = useState<Required>({ key: "", path: "/", comment: "" });
  const [pwLength, setPwLength] = useState("");
  const [pwClasses, setPwClasses] = useState(CLASS_SETS[0].value);
  const [busy, setBusy] = useState(false);
  const save = async (next: Required[]) => {
    setBusy(true);
    try {
      await api.setRequired(next);
      reloadRequired();
      reloadEnvs();
      return true;
    } catch (e) {
      onError(errorText(e));
      return false;
    } finally {
      setBusy(false);
    }
  };
  const rows = required;
  const length = pwLength.trim() ? Number(pwLength) : null;
  const lengthOk = length === null || (Number.isInteger(length) && length >= 8 && length <= 256);
  const keyOk = SECRET_KEY.test(adding.key) && adding.path.startsWith("/") && lengthOk;
  return (
    <Section title="Required keys" aside={<span className="text-[11.5px] text-subtle max-sm:hidden">Every standard environment must set these; typed ones must fit.</span>}>
      {rows.length > 0 && (
        <div className={`${card} mb-2 divide-y divide-line`}>
          {rows.map((r) => (
            <div key={`${r.path}:${r.key}`} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2 text-[12.5px]">
              <span className="font-mono">{r.key}</span>
              {r.path !== "/" && <span className="font-mono text-[11px] text-subtle">{r.path}</span>}
              {r.type && <span className="rounded border border-line-2 px-1 text-[10.5px] text-muted">{TYPE_LABEL[r.type]}</span>}
              {r.pattern && <code className="truncate rounded border border-line-2 px-1 font-mono text-[10.5px] text-muted" title="The whole value must match">/{r.pattern}/</code>}
              {r.comment && <span className="truncate text-[11.5px] text-subtle">{r.comment}</span>}
              {r.password && (
                <span className="rounded border border-line-2 px-1 font-mono text-[10.5px] text-muted" title="A password policy: at least this long, one of each class, nothing else; Generate makes values that fit">
                  {r.password.length}+ {(r.password.classes?.length ? r.password.classes : (["lower", "upper", "digit"] as PasswordClass[])).map((c) => CLASS_SHORT[c]).join(" ")}
                </span>
              )}
              {r.owner && <span className="truncate text-[11.5px] text-muted" title="Who supplies it">{r.owner}</span>}
              <button className={`${ghost} ml-auto`} disabled={busy} onClick={() => save(rows.filter((x) => x !== r))}>
                Remove
              </button>
            </div>
          ))}
        </div>
      )}
      <form
        className="flex flex-wrap items-end gap-2"
        onSubmit={async (ev) => {
          ev.preventDefault();
          if (!keyOk) return;
          const classes = CLASS_SETS.find((s) => s.value === pwClasses)?.classes;
          const next: Required = {
            ...adding,
            key: adding.key.trim(),
            pattern: adding.pattern?.trim() || undefined,
            owner: adding.owner?.trim() || undefined,
            password: length !== null ? { length, classes } : undefined,
          };
          if (await save([...rows.filter((x) => !(x.key === next.key && x.path === next.path)), next])) {
            setAdding({ key: "", path: adding.path, comment: "" });
            setPwLength("");
          }
        }}
      >
        <label className="w-48">
          <span className={label}>Key</span>
          <input value={adding.key} onChange={(e) => setAdding({ ...adding, key: e.target.value.toUpperCase() })} placeholder="PORT" spellCheck={false} className={`${field} h-7 font-mono text-[12px]`} />
        </label>
        <label className="w-28">
          <span className={label}>Folder</span>
          <input value={adding.path} onChange={(e) => setAdding({ ...adding, path: e.target.value })} spellCheck={false} className={`${field} h-7 font-mono text-[12px]`} />
        </label>
        <div>
          <span className={label}>Type</span>
          <Select label="Type" value={adding.type ?? "any"} onChange={(v) => setAdding({ ...adding, type: v === "any" ? undefined : (v as KeyType) })} options={[{ value: "any", label: "any" }, ...KEY_TYPES.map((t) => ({ value: t, label: TYPE_LABEL[t] }))]} className="h-7 w-28" />
        </div>
        <label className="min-w-40 flex-1">
          <span className={label}>Pattern (optional)</span>
          <input value={adding.pattern ?? ""} onChange={(e) => setAdding({ ...adding, pattern: e.target.value })} placeholder="[a-z]{2}-[a-z]+-[0-9]" spellCheck={false} className={`${field} h-7 font-mono text-[12px]`} />
        </label>
        <label className="w-24">
          <span className={label}>Password ≥</span>
          <input value={pwLength} onChange={(e) => setPwLength(e.target.value.replace(/\D/g, ""))} inputMode="numeric" placeholder="32" aria-invalid={!lengthOk} aria-describedby={lengthOk ? undefined : lengthId} className={`${field} h-7 font-mono text-[12px]`} />
        </label>
        {pwLength && (
          <div>
            <span className={label}>Made of</span>
            <Select label="Password classes" value={pwClasses} onChange={setPwClasses} options={CLASS_SETS.map(({ value, label }) => ({ value, label }))} className="h-7 w-44" />
          </div>
        )}
        <label className="w-36">
          <span className={label}>Owner (optional)</span>
          <input value={adding.owner ?? ""} onChange={(e) => setAdding({ ...adding, owner: e.target.value })} placeholder="@payments" maxLength={64} spellCheck={false} className={`${field} h-7 text-[12px]`} />
        </label>
        <button type="submit" className={button} disabled={!keyOk || busy}>
          <Plus className="size-3.5" /> Require
        </button>
        {!lengthOk && <p id={lengthId} className="w-full text-[11.5px] text-danger">A password policy&apos;s length is 8 to 256.</p>}
      </form>
    </Section>
  );
}

/** A backup sealed to a public key the team holds (`roll secrets keygen`): the browser never sees the secret key. */
function Backup() {
  const { api, project } = useSecrets();
  const keyId = useId();
  const [recipient, setRecipient] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState(false);
  const ok = /^[A-Za-z0-9_-]{43}$/.test(recipient.trim());
  const download = async () => {
    setBusy(true);
    setError(null);
    try {
      const b = await api.backup(recipient.trim());
      const url = URL.createObjectURL(new Blob([JSON.stringify(b, null, 2)], { type: "application/json" }));
      const a = document.createElement("a");
      a.href = url;
      a.download = `${project.name}-${new Date().toISOString().slice(0, 10)}.backup`;
      a.click();
      URL.revokeObjectURL(url);
      setDone(true);
    } catch (e) {
      setError(errorText(e));
    }
    setBusy(false);
  };
  return (
    <Section title="Backup" aside={<span className="text-[11.5px] text-subtle max-sm:hidden">Every environment, value, link and policy, sealed to your key.</span>}>
      <form
        className="flex flex-wrap items-end gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          if (ok && !busy) void download();
        }}
      >
        <label className="min-w-72 flex-1">
          <span className={label}>Public key (from roll secrets keygen)</span>
          <input value={recipient} onChange={(e) => setRecipient(e.target.value)} placeholder="base64url, 43 characters" spellCheck={false} className={`${field} h-7 font-mono text-[12px]`} aria-invalid={recipient.trim() !== "" && !ok} aria-describedby={recipient.trim() !== "" && !ok ? keyId : undefined} />
        </label>
        <button type="submit" className={button} disabled={!ok || busy}>
          {busy ? "Sealing…" : "Download backup"}
        </button>
        {recipient.trim() !== "" && !ok && <p id={keyId} className="w-full text-[11.5px] text-danger">A public key is 43 characters of base64url.</p>}
      </form>
      <ErrorNote error={error} onDismiss={() => setError(null)} className="mt-2" />
      <p className="mt-1.5 text-[11.5px] text-muted">
        Only the matching secret key opens it, so the file is safe to keep anywhere.{done ? " Downloaded." : ""} Restore into an empty project with{" "}
        <code className="font-mono text-[11px]">roll secrets -p &lt;project&gt; restore {project.name}.backup --key &lt;secret key file&gt;</code>.
      </p>
    </Section>
  );
}

const KEY_SOURCE: Record<string, string> = {
  kms: "AWS KMS: the key is decrypted at startup and never stored (ROLL_SECRET_KEY_KMS)",
  env: "ROLL_SECRET_KEY on every node",
  file: "a key file this node generated (secrets.key): back it up, or set ROLL_SECRET_KEY",
  missing: "none: secrets are unavailable until ROLL_SECRET_KEY is set",
};

/** Where the deployment key that seals every project's data key comes from, and a rotation's progress. */
function DeploymentKey() {
  const health = useLoad(() => secretsHealth(), []);
  const h = health.data;
  if (!h) return null;
  const warn = h.key === "file" || h.key === "missing";
  return (
    <Section title="Deployment key" aside={<span className="text-[11.5px] text-subtle max-sm:hidden">For the whole server: it seals every project&apos;s data key.</span>}>
      <div className={`${card} flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2 text-[12.5px]`}>
        <KeyRound className={`size-3.5 ${warn ? "text-danger" : "text-muted"}`} />
        <span className={warn ? "text-danger" : ""}>{KEY_SOURCE[h.key] ?? h.key}</span>
        {h.customer_managed > 0 && (
          <span className="text-[11.5px] text-subtle">
            {h.customer_managed} project{h.customer_managed === 1 ? " brings its" : "s bring their"} own key too
          </span>
        )}
        {h.resealed !== null && (
          <span className="ml-auto text-[11.5px] text-subtle">
            {h.resealed === "all" ? "Rotation done: the previous key can be dropped" : `Rotating: ${h.resealed} data key${h.resealed === 1 ? "" : "s"} resealed so far`}
          </span>
        )}
        {h.issuer_pulled?.map((p) => (
          <span key={p.kid} className="basis-full text-[11.5px] text-danger">
            {p.detail}
          </span>
        ))}
      </div>
    </Section>
  );
}

/**
 * The project's customer-managed key: a KMS key in the customer's own AWS account that wraps the
 * data key too, so revoking roll's use of it locks roll out of the project. Admin-only: hidden when
 * the caller can't see it.
 */
function CustomerKey({ onError }: { onError: (e: string) => void }) {
  const { api, project } = useSecrets();
  const current = useLoad(() => api.kms(), [api]);
  const [arn, setArn] = useState("");
  const [busy, setBusy] = useState(false);
  if (current.error || !current.data) return null;
  const key = current.data.key;
  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await f();
      setArn("");
      current.reload();
    } catch (e) {
      onError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Section title="Customer-managed key" aside={<span className="text-[11.5px] text-subtle max-sm:hidden">A KMS key in your own AWS account.</span>}>
      {key ? (
        <div className={`${card} flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2 text-[12.5px]`}>
          <Lock className="size-3.5 text-accent" />
          <code title={key} className="min-w-0 flex-1 truncate font-mono text-[11.5px]">{key}</code>
          <button type="button" className={ghost} disabled={busy} onClick={() => act(() => api.removeKms())}>
            {busy ? "Removing…" : "Remove"}
          </button>
        </div>
      ) : (
        <form
          className="flex flex-wrap items-center gap-2 text-[12.5px]"
          onSubmit={(ev) => {
            ev.preventDefault();
            if (arn.trim()) void act(() => api.setKms(arn.trim()));
          }}
        >
          <input value={arn} onChange={(ev) => setArn(ev.target.value)} placeholder="arn:aws:kms:eu-west-1:123456789012:key/…" aria-label="KMS key ARN" className={`${sized} h-7 min-w-0 flex-1 font-mono text-[11.5px]`} />
          <button type="submit" className={button} disabled={busy || !arn.trim()}>
            {busy ? "Checking the key…" : "Wrap with this key"}
          </button>
        </form>
      )}
      <p className="mt-1.5 text-[11.5px] text-muted">
        {key
          ? "Opening this project's data key needs roll's deployment key and this key. Revoke roll's use of it (or disable it) and roll can't read the project within a minute; remove it here to go back to roll's key alone."
          : "Wrap this project's data key with a key only you control: roll checks it can encrypt and decrypt with it first. Its key policy must let roll's role use it only with the encryption context roll=secrets and project=" + project.id + "."}
      </p>
    </Section>
  );
}

function Retention({ onError }: { onError: (e: string) => void }) {
  const { api, historyDays, reloadEnvs } = useSecrets();
  const [days, setDays] = useState(historyDays?.toString() ?? "");
  const [seen, setSeen] = useState(historyDays);
  if (seen !== historyDays) {
    setSeen(historyDays);
    setDays(historyDays?.toString() ?? "");
  }
  const [busy, setBusy] = useState(false);
  const n = Number(days);
  const ok = days === "" || (Number.isInteger(n) && n >= 1 && n <= 3650);
  const next = days === "" ? null : n;
  return (
    <Section title="Old values" aside={<span className="text-[11.5px] text-subtle">For every environment of the project.</span>}>
      <form
        className="flex flex-wrap items-center gap-2 text-[12.5px]"
        onSubmit={async (ev) => {
          ev.preventDefault();
          if (!ok || next === historyDays) return;
          setBusy(true);
          try {
            await api.setHistoryDays(next);
            reloadEnvs();
          } catch (e) {
            onError(errorText(e));
          } finally {
            setBusy(false);
          }
        }}
      >
        <label className="flex items-center gap-2">
          Keep old values for
          <input value={days} onChange={(ev) => setDays(ev.target.value.trim())} inputMode="numeric" placeholder="∞" aria-label="Days to keep old values" className={`${sized} h-7 w-20 text-center font-mono`} />
          days
        </label>
        <span className="text-[11.5px] text-subtle">{days === "" ? "(blank: forever)" : ""}</span>
        {next !== historyDays && ok && (
          <button type="submit" className={button} disabled={busy}>
            {busy ? "Saving…" : next === null ? "Keep forever" : "Save"}
          </button>
        )}
        {!ok && <span className="text-[11px] text-danger">1–3650 days, or blank for forever</span>}
      </form>
      <p className="mt-1.5 text-[11.5px] text-muted">
        After that, an old version&apos;s value is destroyed for good: history still shows the change, but it can&apos;t be revealed or rolled back to. A secret&apos;s current value is never removed.
      </p>
    </Section>
  );
}

/** Whether credentials found in code are checked with their providers (docs/secrets.md, "Is it live?"). */
function ValidityChecks({ onError }: { onError: (e: string) => void }) {
  const { api, validityChecks, reloadEnvs } = useSecrets();
  const [busy, setBusy] = useState(false);
  const on = validityChecks === "on";
  return (
    <Section title="Validity checks" aside={<span className="text-[11.5px] text-subtle">Off by default.</span>}>
      <label className="flex items-center gap-2 text-[12.5px]">
        <input
          type="checkbox"
          checked={on}
          disabled={busy}
          onChange={async () => {
            setBusy(true);
            try {
              await api.setValidityChecks(on ? "off" : "on");
              reloadEnvs();
            } catch (e) {
              onError(errorText(e));
            } finally {
              setBusy(false);
            }
          }}
        />
        Check credentials found in code with their providers
      </label>
      <p className="mt-1.5 text-[11.5px] text-muted">
        A GitHub, Stripe, Slack, OpenAI or Anthropic key that roll code or <span className="font-mono">roll secrets scan</span> finds and roll doesn&apos;t hold is sent to its
        provider&apos;s own API once a day at most, to say whether it&apos;s live; roll&apos;s own tokens are looked up without being used. An AWS key isn&apos;t tried (that trips
        canary tokens): its account is read from the key id. Nothing else is sent, and the value is never kept.
      </p>
    </Section>
  );
}

/** What a leaked managed key does (docs/secrets.md, "When a value leaks"). */
function LeakRotation({ onError }: { onError: (e: string) => void }) {
  const { api, leakRotate, reloadEnvs } = useSecrets();
  const [busy, setBusy] = useState(false);
  const on = leakRotate === "managed";
  return (
    <Section title="Leaked keys" aside={<span className="text-[11.5px] text-subtle">Off by default.</span>}>
      <label className="flex items-center gap-2 text-[12.5px]">
        <input
          type="checkbox"
          checked={on}
          disabled={busy}
          onChange={async () => {
            setBusy(true);
            try {
              await api.setLeakRotate(on ? "off" : "managed");
              reloadEnvs();
            } catch (e) {
              onError(errorText(e));
            } finally {
              setBusy(false);
            }
          }}
        />
        Rotate a leaked managed key at once
      </label>
      <p className="mt-1.5 text-[11.5px] text-muted">
        When roll code finds a managed key&apos;s value in a change or a scan, roll issues a new credential and revokes the leaked one with no grace period, so whatever still
        holds the old value stops working until it reads again. An environment or folder that needs approvals gets a change request for the rotation instead. Personal values
        and plain values are never rotated. Off, the leak is reported and the change offers a Rotate button.
      </p>
    </Section>
  );
}

/** "Flag keys unchanged for N days": insights mark them stale (only a flag; nothing stops). */
function MaxAge({ env, onError }: { env: Environment; onError: (e: string) => void }) {
  const { api, reloadEnvs } = useSecrets();
  const [days, setDays] = useState(env.max_age_days?.toString() ?? "");
  const [busy, setBusy] = useState(false);
  const n = Number(days);
  const ok = days === "" || (Number.isInteger(n) && n >= 1 && n <= 3650);
  const next = days === "" ? null : n;
  const save = async (v: number | null) => {
    setBusy(true);
    try {
      await api.updateEnvironment(env.slug, { max_age_days: v });
      setDays(v?.toString() ?? "");
      reloadEnvs();
    } catch (e) {
      onError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      className="mt-1.5 flex flex-wrap items-center gap-1.5 pl-12 text-[11.5px] text-muted"
      onSubmit={(ev) => {
        ev.preventDefault();
        if (ok && next !== env.max_age_days) void save(next);
      }}
    >
      <label className="flex items-center gap-1.5" title="Insights flag a key whose value hasn't changed for longer; nothing stops using it">
        Flag keys unchanged for
        <input value={days} onChange={(ev) => setDays(ev.target.value.trim())} inputMode="numeric" placeholder="—" aria-label={`Days before a key in ${env.name} is flagged stale`} className={`${sized} h-6 w-14 px-1.5 text-center font-mono text-[11.5px]`} />
        days
      </label>
      {next !== env.max_age_days && ok && (
        <button type="submit" className={`${button} h-6`} disabled={busy}>
          {next === null ? "Turn off" : "Save"}
        </button>
      )}
      {!ok && <span className="text-[11px] text-danger">1–3650 days, or blank for never</span>}
      {env.max_age_days === null && days === "" && <span className="text-subtle">(off)</span>}
    </form>
  );
}

function Rename({ env, onDone, onError }: { env: Environment; onDone: () => void; onError: (e: string) => void }) {
  const { api, reloadEnvs, go, search } = useSecrets();
  const [slug, setSlug] = useState(env.slug);
  const [name, setName] = useState(env.name);
  const [busy, setBusy] = useState(false);
  const ok = ENV_SLUG.test(slug) && name.trim().length > 0 && name.length <= 48;
  const changed = slug !== env.slug || name !== env.name;
  return (
    <form
      className="fade-in mt-2.5 rounded-lg border border-line-2 bg-panel-2/50 p-2.5 pl-12"
      onSubmit={async (ev) => {
        ev.preventDefault();
        if (!ok || !changed) return;
        setBusy(true);
        try {
          await api.updateEnvironment(env.slug, { ...(slug !== env.slug && { slug }), ...(name !== env.name && { name: name.trim() }) });
          reloadEnvs();
          if (search.env === env.slug) go({ ...search, env: slug }, true);
          onDone();
        } catch (e) {
          onError(errorText(e));
        } finally {
          setBusy(false);
        }
      }}
    >
      <div className="flex flex-wrap items-end gap-2">
        <label className="w-44">
          <span className={label}>Name</span>
          <input autoFocus value={name} onChange={(e) => setName(e.target.value)} maxLength={48} className={`${field} h-7`} />
        </label>
        <label className="w-44">
          <span className={label}>Slug</span>
          <input value={slug} onChange={(e) => setSlug(e.target.value.toLowerCase())} maxLength={32} className={`${field} h-7 font-mono`} />
        </label>
        <button type="submit" className={primary} disabled={!ok || !changed || busy}>
          {busy ? "Saving…" : "Rename"}
        </button>
        <button type="button" className={ghost} onClick={onDone}>
          Cancel
        </button>
      </div>
      {slug !== env.slug && (
        <p className="mt-2 text-[11.5px] text-muted">
          Every reference to it in the project is rewritten in the same step: <span className="font-mono text-soft">{`\${${env.slug}.KEY}`}</span> becomes{" "}
          <span className="font-mono text-soft">{`\${${slug || "…"}.KEY}`}</span>. The CLI's <span className="font-mono">-e {env.slug}</span> and tokens scoped to it need the new slug.
        </p>
      )}
      {!ENV_SLUG.test(slug) && <p className="mt-1 text-[11px] text-danger">1–32 characters of a-z, 0-9 and -, not starting or ending with -.</p>}
    </form>
  );
}

function AddEnvironment({ onAdd }: { onAdd: (slug: string, name: string) => Promise<unknown> }) {
  const [slug, setSlug] = useState("");
  const [name, setName] = useState("");
  const ok = ENV_SLUG.test(slug);
  return (
    <form
      className="mt-3 flex flex-wrap items-end gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        if (ok) onAdd(slug, name.trim()).then(() => (setSlug(""), setName("")));
      }}
    >
      <label className="w-44">
        <span className={label}>Slug</span>
        <input value={slug} onChange={(e) => setSlug(e.target.value.toLowerCase())} placeholder="qa" maxLength={32} className={`${field} h-7 font-mono`} />
      </label>
      <label className="w-52">
        <span className={label}>Name (optional)</span>
        <input value={name} onChange={(e) => setName(e.target.value)} placeholder="QA" maxLength={48} className={`${field} h-7`} />
      </label>
      <button type="submit" className={button} disabled={!ok}>
        <Plus className="size-3.5" /> Add environment
      </button>
    </form>
  );
}

/** `staging:/DB_URL`, `other/dev:/shared (imports it)`, `web (production)`, `vercel prj_1`. */
function breakPlace(b: EnvironmentBreak) {
  const at = b.key ? (b.path === "/" ? `/${b.key}` : `${b.path}/${b.key}`) : b.path;
  const name = b.name ?? "(its name is for admins)";
  switch (b.via) {
    case "service":
      return `${name} (${b.environment})`;
    case "sandbox":
      return `${name}, copying ${b.environment}:${b.path}`;
    case "sync":
    case "identity":
    case "token":
      return name;
    default:
      return `${b.project ? `${b.project}/` : ""}${b.environment}:${at}${b.key ? "" : " (imports it)"}`;
  }
}

/** The delete dialog's groups, in this order: what each kind loses. */
const BREAK_KINDS: { via: EnvironmentBreak["via"][]; title: string; note?: string }[] = [
  { via: ["reference", "import"], title: "Keys and folders" },
  { via: ["service"], title: "Services", note: "their next deploy fails" },
  { via: ["sandbox"], title: "Sandboxes", note: "they lose the values they copy" },
  { via: ["sync"], title: "Syncs", note: "they stop; what they pushed stays at their targets" },
  { via: ["identity", "token"], title: "Identities and tokens", note: "their scope names it" },
];

function DeleteEnvironment({ env, project, onClose, onDelete }: { env: Environment | null; project: string; onClose: () => void; onDelete: (e: Environment, confirm?: string) => Promise<void> }) {
  const { api } = useSecrets();
  const [typed, setTyped] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [kept, setKept] = useState<Environment | null>(env);
  const [preview, setPreview] = useState<EnvironmentDeletion | null>(null);
  if (env && env !== kept) setKept(env);
  const e = env ?? kept;
  useEffect(() => {
    if (!env) return;
    let live = true;
    api.environmentDeletion(env.slug).then(
      (p) => live && setPreview(p),
      (err) => live && setError(errorText(err)),
    );
    return () => {
      live = false;
    };
  }, [api, env]);
  const needType = preview ? preview.confirm : !!e?.protected;
  const breaks = preview?.breaks ?? [];
  const n = preview?.secrets ?? e?.secrets ?? 0;
  const lead = e
    ? `Its ${n} ${n === 1 ? "secret" : "secrets"}, folders, history and requests become unreadable, and what it issued (leases, managed credentials, placeholders, shares) is revoked now. ` +
      (preview ? `It's kept for ${preview.window_days} ${preview.window_days === 1 ? "day" : "days"}: restore it from Home, "Recently deleted", until then.` : "")
    : undefined;
  return (
    <Dialog
      open={!!env}
      onClose={onClose}
      onExited={() => (setTyped(""), setError(null), setKept(null), setPreview(null))}
      busy={busy}
      title={e ? `Delete ${e.name}?` : ""}
      lead={lead}
      footer={
        <>
          <button className={ghost} onClick={onClose}>
            Cancel
          </button>
          <button
            className={dangerButton}
            disabled={busy || !preview || (needType && typed !== e?.slug)}
            onClick={async () => {
              if (!e) return;
              setBusy(true);
              setError(null);
              try {
                await onDelete(e, needType ? typed : undefined);
              } catch (err) {
                setError(errorText(err));
              } finally {
                setBusy(false);
              }
            }}
          >
            {busy ? "Deleting…" : preview?.needs_request ? "Request deletion" : "Delete environment"}
          </button>
        </>
      }
    >
      {breaks.length > 0 && (
        <div className="mb-3">
          <span className={label}>
            {breaks.length === 1 ? "This stops working" : `These ${breaks.length} stop working`} until it's restored or they're changed:
          </span>
          <div className="mt-1 max-h-48 overflow-auto rounded-lg border border-line-2 px-2.5 py-1.5 text-[11.5px]">
            {BREAK_KINDS.map((k) => {
              const these = breaks.filter((b) => k.via.includes(b.via));
              if (these.length === 0) return null;
              return (
                <div key={k.title} className="py-0.5">
                  <div className="text-muted">
                    {k.title}
                    {k.note && `: ${k.note}`}
                  </div>
                  <ul className="font-mono text-soft">
                    {these.map((b, i) => (
                      <li key={`${b.via}:${b.id ?? breakPlace(b)}:${i}`}>
                        {b.via === "identity" || b.via === "token" ? `${b.via} ` : ""}
                        {breakPlace(b)}
                      </li>
                    ))}
                  </ul>
                </div>
              );
            })}
          </div>
        </div>
      )}
      {preview?.needs_request && (
        <p className="mb-3 text-[12.5px] text-muted">
          {e?.name} needs {preview.approvals} {preview.approvals === 1 ? "approval" : "approvals"}: this opens a change request, and it's deleted once that's approved and applied.
        </p>
      )}
      {needType && e && (
        <label className="block">
          <span className={label}>
            {e.protected ? `${e.name} is protected.` : "Something reads it."} Type <span className="font-mono text-fg">{e.slug}</span> to delete it from {project}.
          </span>
          <input autoFocus value={typed} onChange={(ev) => setTyped(ev.target.value)} className={`${field} font-mono`} />
        </label>
      )}
      <ErrorNote error={error} className="mt-2" />
    </Dialog>
  );
}

const UNITS = { minutes: 1, hours: 60, days: 1440 } as const;
type Unit = keyof typeof UNITS;
const MAX_LABELS = 16;

/** `pr=117, change=chg_42` → the labels, or what's wrong with them. */
function parseLabels(text: string): { labels: Record<string, string> } | { error: string } {
  const labels: Record<string, string> = {};
  for (const part of text.split(/[\s,]+/).filter(Boolean)) {
    const [k, v, ...rest] = part.split("=");
    if (rest.length || v === undefined || !LABEL_PART.test(k) || !LABEL_PART.test(v)) return { error: `${part}: labels are key=value, each 1–64 characters of a-z, 0-9, _, . and -` };
    labels[k] = v;
  }
  return Object.keys(labels).length > MAX_LABELS ? { error: `At most ${MAX_LABELS} labels` } : { labels };
}

/** A preview environment by hand: a slug, the standard environment it reads the rest from, labels and an expiry. */
function NewPreview({ onCreated, onError }: { onCreated: (e: Environment) => void; onError: (e: string) => void }) {
  const { api, standard } = useSecrets();
  const [slug, setSlug] = useState("");
  const [base, setBase] = useState<string | null>(null);
  const [labels, setLabels] = useState("");
  const [ttl, setTtl] = useState("1");
  const [unit, setUnit] = useState<Unit>("days");
  const [busy, setBusy] = useState(false);
  const from = base ?? standard.find((e) => e.slug === "staging")?.slug ?? standard[0]?.slug ?? null;
  const parsed = parseLabels(labels);
  const n = ttl.trim() === "" ? null : Number(ttl);
  const ttlOk = n === null || (Number.isInteger(n) && n > 0);
  const slugOk = ENV_SLUG.test(slug);
  const ok = slugOk && !!from && !("error" in parsed) && ttlOk;
  return (
    <form
      className="mt-3 rounded-xl border border-line-2 p-3"
      aria-label="New preview environment"
      onSubmit={async (ev) => {
        ev.preventDefault();
        if (!ok || busy || "error" in parsed || !from) return;
        setBusy(true);
        try {
          const e = await api.createEnvironment({ slug, kind: "ephemeral", base: from, labels: parsed.labels, ttl_minutes: n === null ? undefined : n * UNITS[unit] });
          setSlug("");
          setLabels("");
          onCreated(e);
        } catch (err) {
          onError(errorText(err));
        } finally {
          setBusy(false);
        }
      }}
    >
      <div className="flex flex-wrap items-end gap-2">
        <label className="w-36">
          <span className={label}>Slug</span>
          <input value={slug} onChange={(e) => setSlug(e.target.value.toLowerCase())} placeholder="pr-117" maxLength={32} spellCheck={false} className={`${field} h-7 font-mono`} />
        </label>
        <div className="w-40">
          <span className={label}>Base</span>
          <Select label="Base" value={from} onChange={setBase} options={standard.map((e) => ({ value: e.slug, label: e.name }))} className="h-7 w-40" />
        </div>
        <label className="min-w-40 flex-1">
          <span className={label}>Labels</span>
          <input value={labels} onChange={(e) => setLabels(e.target.value)} placeholder="pr=117, change=chg_42" spellCheck={false} className={`${field} h-7 font-mono text-[12px]`} />
        </label>
        <div>
          <span className={label}>Expires after (blank: never)</span>
          <span className="flex gap-1">
            <input value={ttl} onChange={(e) => setTtl(e.target.value)} inputMode="numeric" aria-label="Expires after" className={`${sized} h-7 w-14 font-mono`} />
            <Select label="Unit" value={unit} onChange={setUnit} options={(Object.keys(UNITS) as Unit[]).map((u) => ({ value: u, label: u }))} className="h-7 w-24" />
          </span>
        </div>
        <button type="submit" className={button} disabled={!ok || busy}>
          <Plus className="size-3.5" /> {busy ? "Creating…" : "Create preview"}
        </button>
      </div>
      {slug && !slugOk && <p className="mt-1.5 text-[11px] text-danger">1–32 characters of a-z, 0-9 and -, not starting or ending with -.</p>}
      {"error" in parsed && <p className="mt-1.5 text-[11px] text-danger">{parsed.error}</p>}
      {!ttlOk && <p className="mt-1.5 text-[11px] text-danger">A whole number above 0, or blank to keep it until it's deleted.</p>}
      <p className="mt-1.5 text-[11px] text-subtle">It stores only what you set in it and reads every other key from {from ?? "its base"} at the same path.</p>
    </form>
  );
}

function Previews({ previews, onError, onChanged }: { previews: Environment[]; onError: (e: string) => void; onChanged: () => void }) {
  const { api, project, go } = useSecrets();
  const [created, setCreated] = useState<string | null>(null);
  const [selector, setSelector] = useState("");
  const [result, setResult] = useState<string | null>(null);
  const labelOk = /^[a-z0-9_.-]+=[a-z0-9_.-]+$/.test(selector);
  return (
    <Section title={`Previews ${previews.length ? previews.length : ""}`.trim()} aside={<span className="text-[11.5px] text-subtle">Ephemeral: they store only overrides and read the rest from their base.</span>}>
      {previews.length === 0 ? (
        <p className="rounded-xl border border-dashed border-line-2 px-3 py-4 text-[12px] text-muted">
          No preview environments. roll previews makes one per change or pull request; make one below, or from the CLI:{" "}
          <span className="font-mono text-soft">roll secrets envs add pr-117 -p {project.name} --base staging --ephemeral</span>
        </p>
      ) : (
        <div className={`${card} divide-y divide-line`}>
          {previews.map((e) => (
            <div key={e.slug} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
              <button onClick={() => go({ env: e.slug })} className={`font-mono text-[12.5px] hover:text-accent hover:underline ${created === e.slug ? "text-accent" : ""}`} title={`Open ${e.slug}`}>
                {e.slug}
              </button>
              <span className="text-[11.5px] text-muted">
                from <b className="font-medium text-soft">{e.base}</b>
              </span>
              <span className="flex flex-wrap gap-1">
                {Object.entries(e.labels).map(([k, v]) => (
                  <span key={k} className="rounded border border-line-2 px-1 font-mono text-[10.5px] text-subtle">
                    {k}={v}
                  </span>
                ))}
              </span>
              <span className="ml-auto font-mono text-[11px] text-subtle">
                {e.secrets} {e.secrets === 1 ? "override" : "overrides"} · {e.expires_at ? `expires ${until(e.expires_at)}` : "no expiry"} · {ago(e.created_at)}
              </span>
              <button
                className={iconButton}
                aria-label={`Delete ${e.slug}`}
                onClick={async () => {
                  if (await confirmAction(`Delete the environment ${e.slug}? Its ${e.secrets} ${e.secrets === 1 ? "override is" : "overrides are"} erased at once: a preview's environment isn't kept in Recently deleted.`, { word: e.slug }))
                    api.deleteEnvironment(e.slug).then(onChanged, (err) => onError(errorText(err)));
                }}
              >
                <Trash2 className="size-3.5" />
              </button>
            </div>
          ))}
        </div>
      )}
      <NewPreview
        onError={onError}
        onCreated={(e) => {
          setCreated(e.slug);
          onChanged();
        }}
      />
      {previews.length > 0 && (
        <form
          className="mt-3 flex flex-wrap items-center gap-2"
          onSubmit={(ev) => {
            ev.preventDefault();
            if (!labelOk) return;
            api.deleteByLabel(selector).then(
              (r) => {
                setResult(r.deleted.length ? `Deleted ${r.deleted.join(", ")}` : "No preview has that label");
                setSelector("");
                onChanged();
              },
              (err) => onError(errorText(err)),
            );
          }}
        >
          <input value={selector} onChange={(e) => setSelector(e.target.value)} placeholder="pr=117" aria-label="Label" className={`${sized} h-7 w-44 font-mono`} />
          <button className={button} disabled={!labelOk}>
            Delete previews with this label
          </button>
          {result && <span className="text-[11.5px] text-muted">{result}</span>}
        </form>
      )}
    </Section>
  );
}
