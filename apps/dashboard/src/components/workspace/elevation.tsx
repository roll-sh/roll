import { Clock, ShieldCheck, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useSession } from "@/lib/accounts-api";
import { useWorkspace } from "@/lib/workspace-store";
import { dismissOffer, offerHref, useElevationOffer } from "@/lib/elevation-offer";
import { Link } from "@/components/link";
import type { Elevation, ElevationAsk, ElevationRole } from "@/lib/access-api";
import { approvalsApi } from "@/lib/access-approvals";
import { ELEVATION_LENGTHS, workspaceApi, type ElevationPolicy, type Role, type WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { approvalsNeeded, askFromLink, confirmFromLink, describeElevation, ELEVATION_REACH, elevationChoices, elevationReach } from "@/lib/workspace-elevation";
import { btn, ErrorNote, input, panel, primary } from "../ui";

/**
 * Time-boxed elevation on a project's Members tab (docs/members-v1-1.md, "Dashboard and CLI"):
 * a member asks for more for a while (the request sheet, opened filled in by `roll access
 * request`'s link), sees their own elevations here and ends them; the project's admins see live
 * ones and set the policy. Hidden while there's nothing to show; rolld decides anyway.
 */
export function ProjectElevation({ project }: { project: WorkspaceProject }) {
  const me: Role | undefined = project.role;
  const [policy, setPolicy] = useState<ElevationPolicy | null>(null);
  const [list, setList] = useState<Elevation[]>([]);
  const [loaded, setLoaded] = useState(false);
  // A confirm link (`?confirm=apr_…`): read once; dropped from the address once it's acted on.
  const [confirmLink, setConfirmLink] = useState(() => (typeof window === "undefined" ? "" : window.location.search));
  const confirmRef = useRef<HTMLButtonElement | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [asking, setAsking] = useState(false);
  const [editing, setEditing] = useState(false);

  const load = useCallback(() => {
    workspaceApi.elevationPolicy(project.id).then(setPolicy, () => setPolicy(null));
    approvalsApi
      .elevations({ project: project.id })
      .then(setList, () => setList([]))
      .finally(() => setLoaded(true));
  }, [project.id]);
  useEffect(load, [load]);

  const choices = useMemo(() => elevationChoices(policy, me), [policy, me]);
  const linked = useMemo(() => (typeof window === "undefined" ? null : askFromLink(window.location.search, choices)), [choices]);
  useEffect(() => {
    if (linked && choices.roles.length) setAsking(true);
  }, [linked, choices.roles.length]);

  const linkedConfirm = useMemo(() => (loaded ? confirmFromLink(confirmLink, list) : null), [loaded, confirmLink, list]);
  const target = linkedConfirm && "confirm" in linkedConfirm ? linkedConfirm.confirm : null;
  useEffect(() => {
    if (!target) return;
    confirmRef.current?.scrollIntoView({ block: "center" });
    confirmRef.current?.focus({ preventScroll: true });
  }, [target]);
  const settleLink = () => {
    if (!confirmLink) return;
    setConfirmLink("");
    const url = new URL(window.location.href);
    url.searchParams.delete("confirm");
    window.history.replaceState(window.history.state, "", url);
  };

  const act = async (f: () => Promise<unknown>) => {
    setError(null);
    try {
      await f();
      settleLink();
      load();
    } catch (e) {
      setError((e as Error).message);
    }
  };
  const shown = list.filter((e) => e.state === "unconfirmed" || e.state === "pending" || e.state === "active");
  const linkNote = linkedConfirm && "note" in linkedConfirm ? linkedConfirm.note : null;
  if (policy === null || (!policy.enabled && !manages(me) && shown.length === 0 && !linkNote)) return null;

  return (
    <section className={`${panel} overflow-hidden`}>
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-line px-4 py-2.5">
        <div>
          <h2 className="text-[13px] font-medium">Time-boxed elevation</h2>
          <p className="text-[12px] text-muted">
            {policy.enabled
              ? `Members ask for more for up to ${policy.max_for}; ${policy.approvals === 1 ? "one approval" : `${policy.approvals} approvals`}, ${policy.protected_approvals} where it reaches a protected environment.`
              : "Off: members can't ask for more for a while."}
          </p>
        </div>
        <div className="flex gap-2">
          {choices.roles.length > 0 && !asking && (
            <button className={primary} onClick={() => setAsking(true)}>
              <ShieldCheck className="size-3.5" strokeWidth={1.5} />
              Request access
            </button>
          )}
          {manages(me) && !editing && (
            <button className={btn} onClick={() => setEditing(true)}>
              Policy
            </button>
          )}
        </div>
      </div>
      <div className="px-4 empty:hidden">
        <ErrorNote error={error} />
      </div>
      {linkNote && (
        <div className="flex items-center justify-between gap-3 border-b border-line px-4 py-2 text-[12px] text-muted">
          {linkNote}
          <button className="text-subtle hover:text-fg" onClick={settleLink} aria-label="Dismiss">
            <X className="size-3.5" strokeWidth={1.5} />
          </button>
        </div>
      )}
      {asking && (
        <RequestSheet
          project={project}
          roles={choices.roles}
          lengths={choices.lengths}
          initial={linked}
          onCancel={() => setAsking(false)}
          onAsk={(ask) =>
            act(async () => {
              await approvalsApi.askElevation(ask);
              setAsking(false);
            })
          }
        />
      )}
      {editing && policy && (
        <PolicyForm
          policy={policy}
          onCancel={() => setEditing(false)}
          onSave={(p) =>
            act(async () => {
              await workspaceApi.setElevationPolicy(project.id, p);
              setEditing(false);
            })
          }
        />
      )}
      {shown.length > 0 && (
        <ul className="divide-y divide-line">
          {shown.map((e) => (
            <li key={e.id} className="flex flex-wrap items-center gap-3 px-4 py-3 text-[13px]">
              <Clock className={`size-3.5 ${e.state === "active" ? "text-accent" : "text-subtle"}`} strokeWidth={1.5} />
              <div className="min-w-0 flex-1">
                <div className="truncate">
                  <span className="font-medium">{e.handle}</span> <span className="text-muted">{describeElevation(e, project.name)}</span>
                </div>
                <div title={e.reason} className="truncate text-[12px] text-subtle">
                  {e.state === "unconfirmed" ? `your token ${e.via ?? ""} asked: approvers see it once you confirm · ` : ""}
                  {e.state === "pending" ? `waiting: ${approvalsNeeded(e)} more approval${approvalsNeeded(e) === 1 ? "" : "s"} · ` : ""}
                  {e.reason}
                </div>
              </div>
              {e.state === "unconfirmed" && (
                <button
                  ref={e.id === target ? confirmRef : undefined}
                  className={primary}
                  onClick={() => void act(() => approvalsApi.confirmElevation(e.id))}
                >
                  <ShieldCheck className="size-3.5" strokeWidth={1.5} />
                  Confirm
                </button>
              )}
              <button className={btn} onClick={() => void act(() => approvalsApi.endElevation(e.id))} title={e.state === "active" ? "End now" : "Withdraw"}>
                <X className="size-3.5" strokeWidth={1.5} />
                {e.state === "active" ? "End now" : "Withdraw"}
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function RequestSheet({
  project,
  roles,
  lengths,
  initial,
  onAsk,
  onCancel,
}: {
  project: WorkspaceProject;
  roles: ElevationRole[];
  lengths: ElevationAsk["for"][];
  initial: { role: ElevationRole; environment: string; for: ElevationAsk["for"]; reason: string } | null;
  onAsk: (ask: ElevationAsk) => Promise<void>;
  onCancel: () => void;
}) {
  const [role, setRole] = useState<ElevationRole>(initial?.role ?? roles.at(-1)!);
  const [env, setEnv] = useState(initial?.environment ?? "");
  const [length, setLength] = useState<ElevationAsk["for"]>(initial?.for ?? (lengths.includes("1h") ? "1h" : lengths[0]!));
  const [reason, setReason] = useState(initial?.reason ?? "");
  const [busy, setBusy] = useState(false);
  const environment = env.trim() || undefined;
  return (
    <form
      className="rise flex flex-col gap-3 border-b border-line p-4"
      onSubmit={async (e) => {
        e.preventDefault();
        setBusy(true);
        await onAsk({ project: project.id, role, environment, for: length, reason: reason.trim() });
        setBusy(false);
      }}
    >
      <div className="grid gap-3 md:grid-cols-3">
        <label className="flex flex-col gap-1">
          <span className="text-[11px] text-subtle">Role</span>
          <select value={role} onChange={(e) => setRole(e.target.value as ElevationRole)} className={`${input} h-[34px]`}>
            {roles.map((r) => (
              <option key={r} value={r}>
                {r}
              </option>
            ))}
          </select>
        </label>
        <label className="flex flex-col gap-1">
          <span className="text-[11px] text-subtle">Environment</span>
          <input value={env} onChange={(e) => setEnv(e.target.value)} placeholder="Leave empty: every environment" className={`${input} font-mono text-[12px]`} />
        </label>
        <label className="flex flex-col gap-1">
          <span className="text-[11px] text-subtle">For</span>
          <select value={length} onChange={(e) => setLength(e.target.value as ElevationAsk["for"])} className={`${input} h-[34px]`}>
            {lengths.map((l) => (
              <option key={l} value={l}>
                {l}
              </option>
            ))}
          </select>
        </label>
      </div>
      <label className="flex flex-col gap-1">
        <span className="text-[11px] text-subtle">Why (the approvers read it)</span>
        <input value={reason} maxLength={500} onChange={(e) => setReason(e.target.value)} placeholder="Rotate the leaked Stripe key" className={input} />
      </label>
      <p className="text-[12px] text-muted">
        Approved, you may {elevationReach(role, environment, length)}, from when it's approved. It ends on its own. {ELEVATION_REACH}
      </p>
      <div className="flex gap-2">
        <button type="submit" disabled={busy || !reason.trim()} className={primary}>
          {busy ? <span className="shimmer">Asking…</span> : "Ask"}
        </button>
        <button type="button" onClick={onCancel} className={btn}>
          Cancel
        </button>
      </div>
    </form>
  );
}

function PolicyForm({ policy, onSave, onCancel }: { policy: ElevationPolicy; onSave: (p: ElevationPolicy) => Promise<void>; onCancel: () => void }) {
  const [p, setP] = useState(policy);
  const [approvers, setApprovers] = useState(policy.approvers.join(", "));
  const [busy, setBusy] = useState(false);
  const count = (v: string) => Math.min(10, Math.max(1, Number(v) || 1));
  return (
    <form
      className="rise flex flex-col gap-3 border-b border-line p-4"
      onSubmit={async (e) => {
        e.preventDefault();
        setBusy(true);
        await onSave({ ...p, approvers: approvers.split(/[\s,]+/).filter(Boolean) });
        setBusy(false);
      }}
    >
      <label className="flex items-center gap-2 text-[13px]">
        <input type="checkbox" checked={p.enabled} onChange={(e) => setP({ ...p, enabled: e.target.checked })} />
        Members may ask for more for a while
      </label>
      <div className="grid gap-3 md:grid-cols-3">
        <label className="flex flex-col gap-1">
          <span className="text-[11px] text-subtle">Approvals</span>
          <input type="number" min={1} max={10} value={p.approvals} onChange={(e) => setP({ ...p, approvals: count(e.target.value) })} className={`${input} font-mono`} />
        </label>
        <label className="flex flex-col gap-1">
          <span className="text-[11px] text-subtle">Where protected</span>
          <input type="number" min={1} max={10} value={p.protected_approvals} onChange={(e) => setP({ ...p, protected_approvals: count(e.target.value) })} className={`${input} font-mono`} />
        </label>
        <label className="flex flex-col gap-1">
          <span className="text-[11px] text-subtle">Longest</span>
          <select value={p.max_for} onChange={(e) => setP({ ...p, max_for: e.target.value as ElevationPolicy["max_for"] })} className={`${input} h-[34px]`}>
            {ELEVATION_LENGTHS.map((l) => (
              <option key={l} value={l}>
                {l}
              </option>
            ))}
          </select>
        </label>
      </div>
      <label className="flex flex-col gap-1">
        <span className="text-[11px] text-subtle">Approvers: role:admin, role:owner, group:grp_…, usr_…</span>
        <input value={approvers} onChange={(e) => setApprovers(e.target.value)} className={`${input} font-mono text-[12px]`} />
      </label>
      <div className="flex flex-wrap gap-3 text-[13px]">
        {(["developer", "admin"] as const).map((r) => (
          <label key={r} className="flex items-center gap-2">
            <input type="checkbox" checked={p.roles.includes(r)} onChange={(e) => setP({ ...p, roles: e.target.checked ? [...p.roles, r] : p.roles.filter((x) => x !== r) })} />
            {r} may be asked for
          </label>
        ))}
      </div>
      <div className="flex gap-2">
        <button type="submit" disabled={busy || p.roles.length === 0} className={primary}>
          {busy ? <span className="shimmer">Saving…</span> : "Save"}
        </button>
        <button type="button" onClick={onCancel} className={btn}>
          Cancel
        </button>
      </div>
    </form>
  );
}

/**
 * The signed-in person's live elevations, above their account in the sidebar ("admin on acme
 * (production) until 14:00"), each with End now. Read again every minute; an admin account has
 * nothing to elevate.
 */
export function ActiveElevations() {
  const session = useSession();
  const ws = useWorkspace();
  const person = session.status === "signed_in" && !session.user.admin;
  const [live, setLive] = useState<Elevation[]>([]);
  const load = useCallback(() => {
    if (person) approvalsApi.elevations({ mine: true, state: "active" }).then(setLive, () => setLive([]));
  }, [person]);
  useEffect(() => {
    load();
    const t = setInterval(load, 60_000);
    return () => clearInterval(t);
  }, [load]);
  if (!person || live.length === 0) return null;
  const name = (id: string) => ws.projects.find((p) => p.id === id)?.name ?? id;
  return (
    <ul className="mt-1 flex flex-col gap-1">
      {live.map((e) => (
        <li key={e.id} title={`${ELEVATION_REACH} ${e.reason}`} className="flex items-center gap-2 rounded-md border border-accent/30 px-2 py-1 text-[12px]">
          <Clock className="size-3.5 shrink-0 text-accent" strokeWidth={1.5} />
          <span className="min-w-0 flex-1 truncate">{describeElevation(e, name(e.project))}</span>
          <button className="text-[11px] text-muted hover:text-fg" onClick={() => void approvalsApi.endElevation(e.id).then(load, load)}>
            End now
          </button>
        </li>
      ))}
    </ul>
  );
}

/**
 * "Request access" for the latest refusal that offered one (a 403's `request`: what the project's
 * elevation policy would let them ask for), above the account in the sidebar, until dismissed.
 */
export function ElevationOfferNote() {
  const offer = useElevationOffer();
  const ws = useWorkspace();
  if (!offer) return null;
  const name = ws.projects.find((p) => p.id === offer.project)?.name ?? offer.project;
  const env = offer.environments?.[0] ? ` (${offer.environments[0]})` : "";
  return (
    <div className="rise mt-1 rounded-md border border-line px-2 py-1.5 text-[12px]">
      <p className="text-muted">
        Your role can&apos;t {offer.action} there. You may ask to be {offer.role} on {name}
        {env} for a while.
      </p>
      <div className="mt-1 flex items-center gap-2">
        <Link href={offerHref(offer)} onClick={dismissOffer} className="text-accent hover:underline">
          Request access
        </Link>
        <button className="text-muted hover:text-fg" onClick={dismissOffer}>
          Dismiss
        </button>
      </div>
    </div>
  );
}
