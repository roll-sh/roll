/**
 * One person's model access in the organizations they run (docs/code/gateway.md, "In an
 * organization"). Both sides of it:
 *
 * - **Theirs** (`OrgShares`, the popup's Organizations): a switch per organization they run.
 * - **The organization's** (`OrgModelAccess`, wherever it would otherwise offer to set up a
 *   gateway, and its bots' settings): whose model access it runs on, with Stop; or, for someone
 *   who has their own and could use it here, the one press that does.
 *
 * The accounts stay in the person's space: nothing here shows one to an organization.
 */

import { useCallback, useEffect, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { Portrait } from "@/components/repo/avatar";
import { signedInHandle } from "@/lib/accounts-session";
import { accessChanged } from "@/lib/agents-access";
import type { GatewayApi, GatewayShare, GatewayShares, SharedGateway } from "@/lib/agents-gateway-api";
import { listNames } from "@/lib/agents-gateway";
import { MODEL_PROVIDERS } from "@/lib/model-access";
import { cn, Switch } from "../ui";
import { message, primaryBtn, Problem, smallBtn, textBtn } from "./shared";

const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
const count = (n: number, one: string, many: string) => (n ? `${n} ${n === 1 ? one : many}` : "");

/** "Used by 3 bots and 2 sandboxes", or nothing yet. */
function usedBy(s: Pick<GatewayShare, "bots" | "machines">): string {
  const by = [count(s.bots, "bot", "bots"), count(s.machines.filter((m) => m.joined).length, "sandbox", "sandboxes")].filter(Boolean);
  return by.length ? `Used by ${by.join(" and ")}` : "";
}

const providerName = (id: string) => MODEL_PROVIDERS.find((p) => p.id === id || p.key === id)?.name ?? id[0].toUpperCase() + id.slice(1).replace(/_/g, " ");

// ── the person's side ──

/** The organizations a person runs, with the ones on their gateway. `null`: not read yet, or not theirs to share. */
export function useShares(gw: GatewayApi | undefined, owner: string, on: boolean) {
  const api = gw?.shares;
  const [all, setAll] = useState<GatewayShares | null>(null);
  const load = useCallback(async () => {
    if (!api || !on) return;
    // The list is the page's extra: without it the gateway shows as it always did.
    setAll(await api.list(owner).catch(() => null));
  }, [api, owner, on]);
  useEffect(() => {
    setAll(null);
    void load();
  }, [load]);
  return { all, setAll, reload: load, any: !!all && all.shares.length + all.orgs.length > 0 };
}

/** What an organization's row says under its name. */
function shareLine(s: GatewayShare): string {
  if (!s.active) return "On, but not in use now";
  return usedBy(s) || "On for its bots and sandboxes";
}

export function OrgShares({ gw, owner, shares, onLimits }: { gw: GatewayApi; owner: string; shares: ReturnType<typeof useShares>; onLimits: () => void }) {
  const [busy, setBusy] = useState<string | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const api = gw.shares;
  const { all, setAll, reload } = shares;
  if (!api || !all) return null;
  const rows = [
    ...all.shares.map((s) => ({ org: s.org, share: s as GatewayShare | null, uses: null as GatewayShares["orgs"][number]["uses"] })),
    ...all.orgs.map((o) => ({ org: { id: o.id, name: o.name }, share: null, uses: o.uses })),
  ].sort((a, b) => a.org.name.localeCompare(b.org.name));
  const turn = async (org: string, on: boolean) => {
    if (!on && !(await confirmAction(`Stop using your model access in ${org}? Its bots and sandboxes can’t reach models through it from now on.`, { action: "Stop using it", keep: "Keep it" }))) return;
    setBusy(org);
    setProblem(null);
    try {
      if (on) setAll(await api.put(owner, org));
      else {
        await api.remove(owner, org);
        await reload();
      }
    } catch (e) {
      setProblem(message(e));
    } finally {
      setBusy(null);
    }
  };
  return (
    <section aria-label="Organizations" className="space-y-3 px-4 py-4 sm:px-6 sm:py-5">
      <div>
        <h3 className="text-[13px] font-medium">Use it in your organizations</h3>
        <p className="mt-1 max-w-[62ch] text-[12.5px] leading-relaxed text-muted">An organization’s bots and sandboxes run on the accounts you connected here. What you add or remove here counts there too, and nobody there can see or change your accounts.</p>
      </div>
      <ul className="divide-y divide-line rounded-lg border border-line-2" aria-label="Your organizations">
        {rows.map(({ org, share, uses }) => {
          const failed = share?.machines.find((m) => m.error);
          return (
            <li key={org.id} className="flex items-center gap-3 px-3 py-2.5">
              <Portrait org name={org.name} size={24} />
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[13px]">{org.name}</span>
                <span className="block text-[12px] break-words text-subtle">
                  {busy === org.name ? <span className="shimmer">{share ? "Turning off…" : "Turning on…"}</span> : share ? shareLine(share) : uses ? (uses.id === org.id ? "Has model access of its own" : `Uses @${uses.name}’s model access`) : "Off"}
                </span>
                {failed && (
                  <span className="block text-[12px] break-words text-danger">
                    {failed.name}: {failed.error}
                  </span>
                )}
              </span>
              <Switch checked={!!share} disabled={busy !== null || !!uses} onCheckedChange={(on) => void turn(org.name, on)} aria-label={`Use it in ${org.name}`} />
            </li>
          );
        })}
      </ul>
      {problem && <Problem>{problem}</Problem>}
      <p className="text-[12px] text-subtle">
        Everyone there but you has the{" "}
        <button type="button" onClick={onLimits} className={cn(textBtn, "inline h-auto p-0 text-[12px] underline underline-offset-2")}>
          members’ limits
        </button>{" "}
        you set. It stops by itself if you leave.
      </p>
    </section>
  );
}

// ── the organization's side ──

/** What an organization without a gateway of its own can run on. */
export interface Sharing {
  /** The gateway it runs on. */
  shared: SharedGateway | null;
  /** The person looking, who has a gateway and may use it here. */
  mine: string | null;
}

/** `owner`'s side of sharing; both `null` where there's nothing to say (a person's own space, an older roll). */
export async function readSharing(gw: GatewayApi, owner: string): Promise<Sharing> {
  const none: Sharing = { shared: null, mine: null };
  const api = gw.shares;
  if (!api) return none;
  const shared = await api.shared(owner).catch(() => null);
  if (shared) return { shared, mine: null };
  const me = await signedInHandle().catch(() => null);
  if (!me || same(me, owner)) return none;
  const [plan, all] = await Promise.all([gw.get(me).catch(() => null), api.list(me).catch(() => null)]);
  return { shared: null, mine: plan && all?.orgs.some((o) => !o.uses && (same(o.name, owner) || o.id === owner)) ? me : null };
}

/** `readSharing` while `on` (the owner has no gateway of its own); `undefined` until it's read. */
export function useSharing(gw: GatewayApi | undefined, owner: string, on: boolean) {
  const [sharing, setSharing] = useState<Sharing | undefined>(undefined);
  const live = useRef(0);
  const reload = useCallback(async () => {
    const n = ++live.current;
    const next = gw && on ? await readSharing(gw, owner) : undefined;
    if (n === live.current) setSharing(next);
  }, [gw, owner, on]);
  useEffect(() => {
    setSharing(undefined);
    void reload();
  }, [reload]);
  return { sharing, reload };
}

/** Whose model access the organization runs on, or the offer to use one's own. Nothing where neither is so. */
export function OrgModelAccess({ gw, owner, sharing, onChanged, className }: { gw: GatewayApi; owner: string; sharing: Sharing | undefined; onChanged: () => void | Promise<void>; className?: string }) {
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [me, setMe] = useState<string | null>(null);
  useEffect(() => void signedInHandle().then(setMe, () => {}), []);
  const api = gw.shares;
  const { shared, mine } = sharing ?? {};
  const who = shared?.from.name ?? mine;
  if (!api || !who) return null;
  const act = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setProblem(null);
    try {
      await fn();
      accessChanged();
      await onChanged();
    } catch (e) {
      setProblem(message(e));
    } finally {
      setBusy(false);
    }
  };
  const stop = async () => {
    if (await confirmAction(`Stop using ${me && same(me, who) ? "your" : `@${who}’s`} model access in ${owner}? Its bots and sandboxes can’t reach models through it from now on.`, { action: "Stop using it", keep: "Keep it" })) await act(() => api.leave(owner));
  };
  const providers = (shared?.providers ?? []).filter((p) => p.ready).map((p) => providerName(p.provider));
  const names = [...new Set(providers)];
  return (
    <section aria-label="Model access" className={cn("rounded-xl border border-line-2 bg-panel px-3.5 py-3 text-left inset-shadow-highlight", className)}>
      <div className="flex flex-wrap items-center gap-3">
        <Portrait name={who} size={28} />
        <div className="min-w-48 flex-1">
          <h4 className="text-[13px] font-medium tracking-[-0.01em]">{shared ? `Runs on ${me && same(me, who) ? "your" : `@${who}’s`} model access` : "Use your model access here"}</h4>
          <p className="mt-0.5 text-[12px] leading-snug text-muted">
            {shared
              ? [names.length ? listNames(names) : "No account works right now", usedBy(shared)].filter(Boolean).join(" · ")
              : `${owner}’s bots and sandboxes run on the accounts you already connected. Nothing to sign in again, and nobody here can see or change them.`}
          </p>
        </div>
        {shared ? (
          <button type="button" disabled={busy} onClick={() => void stop()} className={smallBtn}>
            {busy ? <span className="shimmer">Stopping…</span> : "Stop using it"}
          </button>
        ) : (
          <button type="button" disabled={busy} onClick={() => void act(() => api.put(who, owner))} className={primaryBtn}>
            {busy ? <span className="shimmer">Turning on…</span> : "Use it here"}
          </button>
        )}
      </div>
      {problem && (
        <p role="alert" className="mt-2 text-[12px] text-danger">
          {problem}
        </p>
      )}
    </section>
  );
}
