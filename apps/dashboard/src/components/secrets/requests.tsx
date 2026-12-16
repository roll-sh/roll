import { Check, GitPullRequestArrow, Lock, ShieldAlert, X } from "lucide-react";
import { useReducedMotion } from "@roll/brand";
import { useEffect, useRef, useState } from "react";
import type { Batch, ChangeRequest, Environment, Item, RequestState, RequestValue, SecretsApi } from "@/lib/secrets-api";
import { type Member, workspaceApi } from "@/lib/workspace-api";
import { Dialog } from "../agents/ui/dialog";
import { Segmented } from "../agents/ui/toggle-group";
import { useSecrets } from "./secrets-page";
import { ActorMark, ago, button, card, dangerButton, ErrorNote, errorText, field, ghost, primary, Teach, useLoad } from "./ui";
import { RevealRequests } from "./reveal-requests";
import { MaskedCompare, type Revealed, type Shown } from "./value-compare";

/** A write a protected environment refused, kept so it can become a change request. */
export type Pending = { batch: Batch; why: string; label: string };

/** "production is protected": open a change request with the same operations, and a message for the reviewers. */
export function ApprovalOffer({ env, pending, onOpened, onCancel }: { env: Environment; pending: Pending; onOpened: (r: ChangeRequest) => void; onCancel: () => void }) {
  const { api } = useSecrets();
  const [message, setMessage] = useState(pending.batch.message ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const keys = [...new Set(pending.batch.ops.map((o) => o.key))];
  const openIt = async () => {
    setBusy(true);
    setError(null);
    try {
      onOpened(await api.openRequest(env.slug, { ...pending.batch, message: message || undefined }));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="fade-in rounded-xl border border-accent/40 bg-panel p-3 shadow-card inset-shadow-highlight" role="alert">
      <div className="flex items-start gap-2">
        <Lock className="mt-0.5 size-3.5 shrink-0 text-accent" />
        <div className="min-w-0 flex-1 text-[12.5px]">
          <b className="font-medium">{env.name} is protected.</b>
          {/* The server's reason, unless it only says that again ("production is protected: open a change request"); a folder's gate names who approves. */}
          {!/ is protected: open a change request\.?$/i.test(pending.why) && <span className="text-muted"> {pending.why.replace(/\.$/, "")}.</span>}
          <div className="mt-0.5 text-[11.5px] text-muted">
            Open a change request for {keys.length ? <span className="font-mono text-soft">{keys.join(", ")}</span> : "this change"}: it applies once it has {Math.max(1, env.approvals)}{" "}
            {env.approvals > 1 ? "approvals" : "approval"} from someone other than you.
          </div>
        </div>
      </div>
      <div className="mt-2.5 flex flex-wrap items-center gap-2 pl-5.5">
        <input value={message} onChange={(e) => setMessage(e.target.value)} placeholder="Why (for the reviewers)" className={`${field} max-w-sm flex-1 max-sm:max-w-none max-sm:basis-full`} />
        <button className={primary} onClick={openIt} disabled={busy}>
          <GitPullRequestArrow className="size-3.5" /> {busy ? "Opening…" : "Open a change request"}
        </button>
        <button className={ghost} onClick={onCancel}>
          Discard
        </button>
      </div>
      <ErrorNote error={error} className="mt-2" />
    </div>
  );
}

const STATE_TONE: Record<RequestState, string> = {
  open: "text-accent",
  approved: "text-ok",
  applied: "text-subtle",
  rejected: "text-danger",
  closed: "text-subtle",
  stale: "text-danger",
};

/** What the Open tab holds: every request still waiting on someone (a review, an Apply, a Reopen). */
const OPEN: RequestState[] = ["open", "approved", "rejected"];

/** An environment's open requests (`OPEN`), the approved ones first (an Apply away), then newest first. */
export async function openRequests(api: SecretsApi, env: string): Promise<ChangeRequest[]> {
  const lists = await Promise.all(OPEN.map((s) => api.requests(env, s)));
  return lists.flat().sort((a, b) => Number(b.state === "approved") - Number(a.state === "approved") || b.at - a.at || (a.id < b.id ? 1 : -1));
}

/** How many requests the All tab reads at a time. */
const REQUESTS_PAGE = 50;

/**
 * An environment's change requests: review, apply (or bypass, as an admin), close. `focus`: the
 * request a link names (`?request=`, the approvers' mail), shown first and picked out whatever its
 * state, on either tab.
 */
export function RequestsPanel({ env, focus, onChanged }: { env: Environment; focus?: string; onChanged: () => void }) {
  const { api, project } = useSecrets();
  const [state, setState] = useState<"open" | "all">("open");
  // Open: every one still waiting on someone. All: a page at a time, newest first, Older reading back.
  const list = useLoad((): Promise<{ requests: ChangeRequest[]; next?: string }> => (state === "open" ? openRequests(api, env.slug).then((requests) => ({ requests })) : api.requestsPage(env.slug, { limit: REQUESTS_PAGE })), [api, env.slug, state]);
  const [older, setOlder] = useState<{ requests: ChangeRequest[]; next?: string } | null>(null);
  const [reading, setReading] = useState(false);
  const [olderError, setOlderError] = useState<string | null>(null);
  // Which tab and environment an Older read is for: one answering after a switch is dropped.
  const reads = useRef(0);
  useEffect(() => {
    reads.current++;
    setOlder(null);
    setOlderError(null);
    setReading(false);
  }, [env.slug, state]);
  const cursor = older ? older.next : list.data?.next;
  const readOlder = async () => {
    if (!cursor || reading) return;
    const n = reads.current;
    setReading(true);
    setOlderError(null);
    try {
      const page = await api.requestsPage(env.slug, { limit: REQUESTS_PAGE, before: cursor });
      if (n === reads.current) setOlder((had) => ({ requests: [...(had?.requests ?? []), ...page.requests], next: page.next }));
    } catch (e) {
      if (n === reads.current) setOlderError(errorText(e));
    } finally {
      if (n === reads.current) setReading(false);
    }
  };
  const linked = useLoad(() => (focus ? api.request(env.slug, focus) : Promise.resolve(null)), [api, env.slug, focus]);
  const pinned = linked.data;
  const rows = [...(list.data?.requests ?? []), ...(older?.requests ?? [])].filter((r) => r.id !== pinned?.id);
  // The project's people by id, to name an author or a reviewer (only ids without it).
  const members = useLoad(() => workspaceApi.members(project.id).catch((): Member[] => []), [project.id]);
  const name = (who: string) => members.data?.find((m) => m.user === who)?.handle ?? who;
  const changed = (next: ChangeRequest) => {
    if (list.data) list.set({ ...list.data, requests: list.data.requests.map((x) => (x.id === next.id ? next : x)) });
    setOlder((had) => had && { ...had, requests: had.requests.map((x) => (x.id === next.id ? next : x)) });
    if (pinned?.id === next.id) linked.set(next);
    onChanged();
  };
  return (
    <div className="space-y-3 px-3 pt-3 pb-8">
      {env.reveal_approval && <RevealRequests env={env} />}
      <div className="flex items-center gap-2">
        <Segmented
          label="Requests"
          value={state}
          onChange={setState}
          options={[
            { value: "open", label: <span className="px-1.5 text-[11.5px]">Open</span>, title: "Waiting for approval, approved and ready to apply, or rejected" },
            { value: "all", label: <span className="px-1.5 text-[11.5px]">All</span>, title: "Every request, applied, closed and stale ones too" },
          ]}
        />
        <span className="text-[11.5px] text-subtle max-sm:hidden">{state === "open" ? "Waiting for approval, ready to apply, or rejected" : "Applied, closed and stale ones too"}</span>
      </div>
      <ErrorNote error={list.error} />
      {focus && <ErrorNote error={linked.error && `The request in the link, ${focus}, didn't load: ${linked.error}`} />}
      {pinned && <RequestCard key={pinned.id} env={env} request={pinned} name={name} onChanged={changed} picked />}
      {list.data && rows.length === 0 && !pinned && (
        <Teach title={state === "open" ? "No open change requests" : "No change requests yet"} cli={[`roll secrets envs ls -p ${project.name}`]}>
          {env.protected
            ? `Writes to ${env.name} open a request here instead of applying. Someone other than the author approves it, then it applies as one change.`
            : `${env.name} isn't protected, so writes apply at once. Protect it in Settings to require approvals.`}
        </Teach>
      )}
      {rows.map((r) => (
        <RequestCard
          key={r.id}
          env={env}
          request={r}
          name={name}
          onChanged={changed}
        />
      ))}
      {state === "all" && cursor && (
        <div className="flex items-center gap-3">
          <button type="button" className={button} disabled={reading} onClick={() => void readOlder()}>
            {reading ? "Reading…" : "Older"}
          </button>
          {olderError && (
            <span role="alert" className="text-[11.5px] text-danger">
              {olderError}
            </span>
          )}
        </div>
      )}
    </div>
  );
}

export function ItemWhat({ item }: { item: Item }) {
  return (
    <span className="flex min-w-0 items-center gap-2 text-[12px]">
      <span title={item.key} className="truncate font-mono">{item.key}</span>
      {item.type === "personal" && <span className="text-[10.5px] text-accent">personal</span>}
      {item.path !== "/" && <span className="font-mono text-[10.5px] text-subtle">{item.path}</span>}
      <span className="flex gap-1">
        {item.what.map((w) => (
          <span key={w} className={`rounded border px-1 text-[10.5px] ${w === "deleted" ? "border-danger/40 text-danger" : w === "added" ? "border-ok/40 text-ok" : "border-line-2 text-muted"}`}>
            {w}
          </span>
        ))}
      </span>
      <span className="ml-auto shrink-0 font-mono text-[10.5px] text-faint" title="Fingerprints: equal values have equal fingerprints; no value is shown">
        {item.from_fp?.slice(0, 6) ?? "—"} → {item.to_fp?.slice(0, 6) ?? "—"}
      </span>
    </span>
  );
}

/** A request item's values now and after it applies, for `ValueCompare`. */
function sides(i: Item, v: RequestValue): Revealed {
  const now: Shown = { value: v.now, link: v.now_link, empty: i.what.includes("added") ? "not set" : "no stored value" };
  const after: Shown = v.delete ? { value: null, link: null, empty: "deleted" } : v.proposed !== null || v.proposed_link ? { value: v.proposed, link: v.proposed_link, empty: "" } : { ...now, empty: "unchanged" };
  return { before: now, after, note: v.proposed_weak ? `The proposed value is easy to guess: ${v.proposed_weak}.` : undefined };
}

/** Someone as the request names them: their handle in the project, with the id on hover. */
function Who({ who, name, you }: { who: string; name: (who: string) => string; you?: boolean }) {
  return (
    <span title={who} className="inline-flex min-w-0 items-center gap-1">
      <ActorMark who={name(who)} />
      {you && <span className="text-subtle">(you)</span>}
    </span>
  );
}

/**
 * Applying past an environment's approvals: a deliberate step, with a reason that goes in the audit
 * log beside the admin's name (`reason` on the API, required).
 */
export function BypassDialog({ open, onClose, title, what, onConfirm }: { open: boolean; onClose: () => void; title: string; what: string; onConfirm: (reason: string) => Promise<void> }) {
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const go = async () => {
    setBusy(true);
    setError(null);
    try {
      await onConfirm(reason.trim());
      setReason("");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog
      open={open}
      onClose={onClose}
      busy={busy}
      title={title}
      lead={`${what} without the approvals it needs. Admins can; the reason goes in the audit log with your name.`}
      footer={
        <>
          <button className={ghost} onClick={onClose}>
            Cancel
          </button>
          <button className={dangerButton} disabled={busy || !reason.trim()} onClick={go}>
            <ShieldAlert className="size-3.5" /> {busy ? "Applying…" : "Apply without approval"}
          </button>
        </>
      }
    >
      <label className="block text-[12px]">
        <span className="mb-1 block font-medium text-soft">Why can't this wait for an approval?</span>
        <textarea value={reason} onChange={(e) => setReason(e.target.value)} rows={3} maxLength={500} className={`${field} h-auto w-full py-1.5`} placeholder="An outage: the old key was revoked upstream and nobody else is on call" autoFocus />
      </label>
      <ErrorNote error={error} className="mt-2" />
    </Dialog>
  );
}

/** An approval older than its gate's `approval_ttl_days` doesn't count any more. */
const expired = (at: number, days: number) => Date.now() - at > days * 86_400_000;

function RequestCard({ env, request: r, name, onChanged, picked = false }: { env: Environment; request: ChangeRequest; name: (who: string) => string; onChanged: (r: ChangeRequest) => void; picked?: boolean }) {
  const { api } = useSecrets();
  const el = useRef<HTMLElement>(null);
  const reduced = useReducedMotion();
  // The request a link named: brought into view once, where the panel scrolled.
  useEffect(() => {
    if (picked) el.current?.scrollIntoView?.({ block: "nearest", behavior: reduced ? "auto" : "smooth" });
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once, when it's first shown
  }, [picked]);
  const [comment, setComment] = useState("");
  const [busy, setBusy] = useState(false);
  const [bypassing, setBypassing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const act = async (run: () => Promise<ChangeRequest>) => {
    setBusy(true);
    setError(null);
    try {
      onChanged(await run());
      setComment("");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const live = r.state === "open" || r.state === "approved";
  // A reject is a review like any other: a rejected request can still be reviewed, or asked again.
  // Offered to those whose review would count (the API's `may_review`; a server without it says
  // only `waiting_on_you`), never to every reader: the server refuses the rest.
  const reviewable = (r.state === "open" || r.state === "rejected") && (r.may_review ?? r.waiting_on_you);
  const ttl = Math.min(...r.gates.map((g) => g.approval_ttl_days ?? 7));
  // One item's values, now and after, for a reviewer who may reveal it (it has fingerprints):
  // revealed and audited alone, masked again like Reveal.
  const reveal = (i: Item) => async () => {
    const v = (await api.requestValues(env.slug, r.id, { key: i.key, path: i.path })).find((x) => x.key === i.key && x.path === i.path && x.type === i.type);
    if (!v) throw new Error(`${i.key}'s values aren't yours to see`);
    return sides(i, v);
  };
  return (
    <article ref={el} aria-current={picked || undefined} className={`${card} p-3 ${picked ? "ring-1 ring-accent/50" : ""}`}>
      <header className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span className="font-mono text-[11px] text-subtle">{r.id}</span>
        <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{r.message || "No message"}</span>
        {r.waiting_on_you && r.may_review !== false && <span className="rounded border border-accent/40 px-1 text-[10.5px] font-medium text-accent">waiting on you</span>}
        <span className={`text-[11.5px] font-medium ${STATE_TONE[r.state]}`}>{r.state}</span>
        <span className="font-mono text-[11px] text-muted tabular-nums" title="Approvals">
          {r.approvals}/{r.approvals_needed}
        </span>
      </header>
      <p className="mt-0.5 flex items-center gap-1.5 text-[11px] text-subtle">
        <Who who={r.by} name={name} you={r.yours} /> · {ago(r.at)}
        {r.path !== "/" && <span className="font-mono">· {r.path}</span>}
        {r.applied_seq !== null && <span>· applied as change #{r.applied_seq}</span>}
        {/* Applied short of its approvals: an admin's bypass, whose reason is in the audit log (the request keeps none). */}
        {r.state === "applied" && r.approvals < r.approvals_needed && (
          <span className="font-medium text-fg" title="An admin applied it without the approvals it needed; the reason they gave is in the audit log">
            · without approval
          </span>
        )}
        {r.outcome && <span>· {r.outcome}</span>}
      </p>
      {r.gates.length > 1 || r.gates.some((g) => g.path) ? (
        <p className="mt-1 flex flex-wrap gap-1.5 text-[10.5px]">
          {r.gates.map((g) => (
            <span key={g.path ?? "env"} className={`rounded border border-line-2 px-1 font-mono ${g.approved >= g.approvals ? "text-ok" : "text-muted"}`} title={g.approvers?.length ? `approvers: ${g.approvers.join(", ")}` : "any approver"}>
              {g.path ?? r.environment} {g.approved}/{g.approvals}
            </span>
          ))}
        </p>
      ) : null}
      <ul className="mt-2 divide-y divide-line rounded-lg border border-line-2 bg-panel-2/60 px-2.5">
        {r.items.map((i) => (
          <li key={`${i.path}:${i.key}:${i.type}`} className="py-1.5">
            <ItemWhat item={i} />
            {live && (i.from_fp || i.to_fp) && <MaskedCompare key={`${r.id}:${i.path}:${i.key}`} load={reveal(i)} labels={["now", "after"]} held={[!!i.from_fp, !!i.to_fp]} />}
          </li>
        ))}
      </ul>
      {r.reviews.length > 0 && (
        <ul className="mt-2 space-y-1 text-[11.5px]">
          {r.reviews.map((v) => (
            <li key={`${v.by}:${v.at}`} className="flex items-center gap-1.5 text-muted">
              {v.verdict === "approve" ? <Check className="size-3.5 text-ok" /> : <X className="size-3.5 text-danger" />}
              <Who who={v.by} name={name} />
              {v.verdict === "approve" && (r.state === "open" || r.state === "approved") && expired(v.at, ttl) && (
                <span className="text-subtle" title={`An approval counts for ${ttl} days here; this one no longer does`}>
                  · expired
                </span>
              )}
              {v.comment && <span className="truncate text-soft">“{v.comment}”</span>}
              <span className="ml-auto text-subtle">{ago(v.at)}</span>
            </li>
          ))}
        </ul>
      )}
      {r.state === "stale" && <p className="mt-2 text-[11.5px] text-danger">A key it touches changed since it was opened. Close it and open a fresh one.</p>}
      {/* Said where it matters: once the request has an approval that could run out. */}
      {live && r.reviews.some((v) => v.verdict === "approve") && <p className="mt-2 text-[11px] text-subtle">An approval counts for {ttl} days: an older one doesn't when it's applied.</p>}
      {(live || r.state === "rejected" || r.state === "stale") && (
        <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
          {r.state === "open" && r.yours && <span className="text-[11.5px] text-muted">You opened this: waiting for another person to approve it.</span>}
          {r.state === "rejected" && r.yours && (
            <>
              <span className="text-[11.5px] text-muted">Rejected. Ask the reviewers again once you've answered them: every approver decides again.</span>
              <button disabled={busy} className={button} onClick={() => act(() => api.reopen(env.slug, r.id))}>
                Reopen
              </button>
            </>
          )}
          {reviewable && (
            <>
              <input value={comment} onChange={(e) => setComment(e.target.value)} placeholder="Comment (optional)" className={`${field} h-7 w-full min-w-40 flex-1 sm:max-w-xs`} />
              <button disabled={busy} className={button} onClick={() => act(() => api.review(env.slug, r.id, "approve", comment || undefined))}>
                <Check className="size-3.5" /> Approve
              </button>
              <button disabled={busy} className={dangerButton} onClick={() => act(() => api.review(env.slug, r.id, "reject", comment || undefined))}>
                Reject
              </button>
            </>
          )}
          <span className="ml-auto" />
          {r.state === "approved" ? (
            <button disabled={busy} className={primary} onClick={() => act(() => api.apply(env.slug, r.id))}>
              Apply
            </button>
          ) : r.state === "open" ? (
            <button disabled={busy} className={button} onClick={() => setBypassing(true)} title={env.bypass ? "Only those on this environment's bypass list: asks why, and records it in the audit log" : "Admins only: asks why, and records it in the audit log"}>
              <ShieldAlert className="size-3.5" /> Apply without approval…
            </button>
          ) : null}
          <button disabled={busy} className={r.state === "stale" ? button : ghost} onClick={() => act(() => api.close(env.slug, r.id))}>
            Close
          </button>
        </div>
      )}
      <ErrorNote error={error} className="mt-2" />
      <BypassDialog
        open={bypassing}
        onClose={() => setBypassing(false)}
        title={`Apply ${r.id} to ${env.name} without approval?`}
        what={`This applies ${r.items.length === 1 ? r.items[0].key : `${r.items.length} keys`} to ${env.name}`}
        onConfirm={async (reason) => {
          onChanged(await api.apply(env.slug, r.id, reason));
          setBypassing(false);
        }}
      />
    </article>
  );
}
