import { ArrowRight, Check, CircleAlert, LoaderCircle } from "lucide-react";
import { useEffect, useState } from "react";
import { appLogo } from "@/lib/app-logo";
import { appsApi, type AppEvent, type Pending, type Service } from "@/lib/apps-api";
import { refreshInventory } from "@/lib/workspace-store";
import { ShellDialog as Dialog } from "../lazy-dialogs";
import { Face } from "../resource/face";
import { bareEnv, type Env } from "../resource/service/data";
import { fieldName, liveRun, reachMoved, rebuildsOf, valueOf } from "../resource/service/model";
import { envName, sentence, stamp } from "../resource/service/words";
import type { May } from "./may";
import type { Change } from "./staged-changes";
import { Exact } from "./exact";
import { trouble } from "./trouble";

/** One thing that changes: what it was where that's known, and what it becomes. A variable or a secret is its name alone. */
type Line = { name: string; code?: boolean; was?: string; is: string };
type Read = { env: Env; lines: Line[]; /** What it's built with changed too: the live commit is built again, or the newest. */ build?: { revision?: string } };
type Went = { state: "going" } | { state: "gone"; waits: boolean } | { state: "failed"; why: string; exact?: string };

const keyOf = (c: Change) => `${c.service}/${c.env}`;
const same = (a: unknown, b: unknown) => JSON.stringify(a ?? null) === JSON.stringify(b ?? null);
const FOLD = 8;

/** What the next deploy of an environment changes, line by line. */
export function readChange(service: Service, env: Env, pending: Pending, events: readonly AppEvent[]): Read {
  const since = env.active?.created_at ?? 0;
  const run: Record<string, unknown> = { ...service.run, ...env.run };
  const was: Record<string, unknown> = { ...liveRun({ service, env, events: [...events], pending }, since) };
  const line = (key: string, before: unknown, after: unknown): Line => {
    const [from, to] = [same(before, after) || before === undefined ? undefined : valueOf(key, before), after === undefined ? undefined : valueOf(key, after)];
    return { name: fieldName(key), was: to && from, is: to ?? "changed" };
  };
  // Uploaded files are built when they're sent again, which nobody does from here.
  const built = service.source.kind === "upload" ? [] : rebuildsOf(events, since);
  const v = pending.variables;
  const lines: Line[] = [
    ...pending.run.map((f) => line(f, was[f], run[f])),
    ...built.map((c) => line(c.key, c.before, c.after)),
    ...(reachMoved(events, env.name, since) ? [{ name: fieldName("egress"), is: "changed" }] : []),
    ...(v?.added ?? []).map((name) => ({ name, code: true, is: "new" })),
    ...(v?.changed ?? []).map((name) => ({ name, code: true, is: "changed" })),
    ...(v?.removed ?? []).map((name) => ({ name, code: true, is: "removed" })),
    ...(pending.secrets ? [{ name: "Shared secrets", is: "changed" }] : []),
  ];
  return { env, lines, build: built.length ? { revision: built.some((c) => c.key.startsWith("source.")) ? undefined : (env.active?.revision ?? undefined) } : undefined };
}

/** What waits in a project, app by app: what it was, what it becomes, and what's in its way, before anything is pressed. */
export function DeployChanges({ changes: now, services, may, only, open, onClose, look }: {
  changes: readonly Change[];
  services: readonly Service[];
  may: May;
  /** Asked for on one card: the others are there, and not picked. */
  only?: string;
  open: boolean;
  onClose: () => void;
  /** Goes where it's followed, or where what stops it is changed. */
  look: { app: (change: Change) => void; stops: () => void; role: () => void };
}) {
  const [changes, setChanges] = useState<readonly Change[]>([]);
  const [read, setRead] = useState<Readonly<Record<string, Read | "unread">>>({});
  const [left, setLeft] = useState<ReadonlySet<string>>(new Set());
  const [went, setWent] = useState<Readonly<Record<string, Went>>>({});
  const [all, setAll] = useState<ReadonlySet<string>>(new Set());

  // As it was when it opened: a list that moves under the pointer would deploy what nobody read.
  useEffect(() => {
    if (!open) return;
    setChanges(now);
    setRead({});
    setWent({});
    setAll(new Set());
    setLeft(new Set(only ? now.filter((c) => `service:${c.service}` !== only).map(keyOf) : []));
    let live = true;
    // Who changed what says what it was. Without it only what it becomes is said.
    const events = new Map<string, Promise<AppEvent[]>>();
    for (const c of now) {
      if (!events.has(c.service)) events.set(c.service, appsApi.activity(c.service, true).catch(() => []));
      const service = services.find((s) => s.id === c.service);
      Promise.all([service ?? appsApi.service(c.service), appsApi.environment(c.service, c.env).then(bareEnv), appsApi.pending(c.service, c.env), events.get(c.service)!]).then(
        (of) => live && setRead((r) => ({ ...r, [keyOf(c)]: readChange(...of) })),
        () => live && setRead((r) => ({ ...r, [keyOf(c)]: "unread" })),
      );
    }
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- each time it opens
  }, [open]);

  /** Why this one can't go, and what helps. */
  const stopped = (c: Change): { why: string; help?: { name: string; run: () => void } } | undefined => {
    if (!may.deploys(`service:${c.service}`, c.env)) return { why: `You may not deploy to ${envName(c.env)}.`, help: { name: "Ask", run: look.role } };
    const r = read[keyOf(c)];
    if (!r || r === "unread") return;
    const { frozen, freeze, paused } = r.env;
    if (frozen) return { why: `Deploys are stopped${freeze?.until ? ` until ${stamp(freeze.until)}` : ""}.${freeze?.reason ? ` ${sentence(freeze.reason).replace(/([^.!?])$/, "$1.")}` : ""}`, help: { name: "See who stopped them", run: look.stops } };
    if (paused) return { why: "It's paused. It deploys once somebody resumes it.", help: { name: "Open it", run: () => look.app(c) } };
  };
  const goes = (c: Change) => !left.has(keyOf(c)) && went[keyOf(c)]?.state !== "gone" && !stopped(c);
  const picked = changes.filter(goes);
  const busy = Object.values(went).some((o) => o.state === "going");
  const failed = picked.some((c) => went[keyOf(c)]?.state === "failed");
  const sent = !busy && Object.values(went).some((o) => o.state === "gone");
  const reading = changes.some((c) => !read[keyOf(c)]);

  const deploy = async () => {
    const say = (c: Change, how: Went) => setWent((o) => ({ ...o, [keyOf(c)]: how }));
    picked.forEach((c) => say(c, { state: "going" }));
    await Promise.all(
      picked.map(async (c) => {
        const r = read[keyOf(c)];
        const known = r === "unread" ? undefined : r;
        try {
          await (known?.build ? appsApi.deploy(c.service, c.env, { revision: known.build.revision }) : appsApi.redeploy(c.service, c.env));
          say(c, { state: "gone", waits: !!known?.env.approvals });
        } catch (e) {
          const { says: why, exact } = trouble(e, "roll couldn't deploy it just now.");
          say(c, { state: "failed", why, exact });
        }
      }),
    );
    await refreshInventory().catch(() => {});
  };
  const text = "min-h-6 rounded text-[12.5px] font-medium text-accent hover:underline";

  return (
    <Dialog
      open={open}
      onClose={onClose}
      busy={busy}
      title="Changes to deploy"
      lead="Restarts what's live now with these changes."
      footer={
        <>
          <button type="button" autoFocus onClick={onClose} disabled={busy} className="h-8 rounded-md px-3 text-[12.5px] text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-50">
            {sent ? "Close" : "Cancel"}
          </button>
          {!(sent && !picked.length) && (
            <button type="button" onClick={() => void deploy()} disabled={busy || reading || !picked.length} className="h-8 rounded-md bg-fg px-3 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-50">
              {busy ? "One moment…" : `${failed ? "Try" : "Deploy"} ${picked.length > 1 || changes.length > 1 ? picked.length : ""}${failed ? " again" : ""}`.replace(/ +/g, " ").trim()}
            </button>
          )}
        </>
      }
    >
      <ul className="divide-y divide-line text-[13px]">
        {changes.map((c) => {
          const k = keyOf(c);
          const [r, how, stop] = [read[k], went[k], stopped(c)];
          const service = services.find((s) => s.id === c.service);
          const lines = r && r !== "unread" ? r.lines : [];
          const shown = all.has(k) ? lines : lines.slice(0, lines.length > FOLD + 1 ? FOLD : lines.length);
          return (
            <li key={k} className="py-3.5 first:pt-1 last:pb-1">
              <label className="flex items-center gap-2.5">
                <span className="grid size-4 shrink-0 place-items-center">
                  {how?.state === "going" ? (
                    <LoaderCircle className="size-3.5 animate-spin text-muted" />
                  ) : how?.state === "gone" ? (
                    <Check className="size-4 text-accent" strokeWidth={1.75} />
                  ) : (
                    <input
                      type="checkbox"
                      className="size-3.5 accent-[var(--accent)]"
                      checked={goes(c)}
                      disabled={!!stop}
                      aria-label={`${c.name} in ${envName(c.env)}`}
                      onChange={(e) => {
                        const next = new Set(left);
                        if (e.target.checked) next.delete(k);
                        else next.add(k);
                        setLeft(next);
                      }}
                    />
                  )}
                </span>
                <span aria-hidden className="contents">
                  <Face kind="service" logo={service && appLogo(service)} size={20} />
                </span>
                <span className="min-w-0 truncate font-medium">{c.name}</span>
                <span className="shrink-0 text-muted">{envName(c.env)}</span>
              </label>
              <div className="pt-2 pl-[26px] text-[12.5px]">
                {!r && <div className="skeleton-in h-4 w-48 rounded bg-line-2" />}
                {r === "unread" && <p className="text-muted">What changed couldn't be read.</p>}
                {r && r !== "unread" && !lines.length && <p className="text-muted">A connection or a shared secret changed.</p>}
                {lines.length > 0 && (
                  <dl className="grid grid-cols-2 gap-x-4 gap-y-1.5">
                    {shown.map((l) => (
                      <div key={l.name} className="contents">
                        <dt className={`truncate text-muted ${l.code ? "font-mono text-[12px]" : ""}`} title={l.name}>
                          {l.name}
                        </dt>
                        <dd className="flex min-w-0 items-center gap-1.5 tabular-nums" title={l.was ? `${l.was} to ${l.is}` : undefined}>
                          {l.was && (
                            <>
                              <span className="min-w-0 truncate text-subtle">{l.was}</span>
                              <ArrowRight aria-label="to" className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
                            </>
                          )}
                          <span className="min-w-0 truncate">{l.is}</span>
                        </dd>
                      </div>
                    ))}
                  </dl>
                )}
                {shown.length < lines.length && (
                  <button type="button" className={`${text} mt-1.5`} onClick={() => setAll(new Set(all).add(k))}>
                    {lines.length - shown.length} more
                  </button>
                )}
                {stop && !how && (
                  <p className="mt-2.5 flex items-start gap-2 leading-5">
                    <CircleAlert className="mt-0.5 size-4 shrink-0 text-muted" strokeWidth={1.5} />
                    <span>
                      {stop.why}{" "}
                      {stop.help && (
                        <button type="button" className={text} onClick={() => (onClose(), stop.help!.run())}>
                          {stop.help.name}
                        </button>
                      )}
                    </span>
                  </p>
                )}
                {!stop && !how && r && r !== "unread" && !!r.env.approvals && <p className="mt-2.5 text-muted">{r.env.approvals === 1 ? "Somebody else says yes before it goes live." : `${r.env.approvals} others say yes before it goes live.`}</p>}
                {how?.state === "failed" && (
                  <div role="alert" className="mt-2.5 text-danger">
                    {how.why}
                    <Exact key={how.exact} text={how.exact} />
                  </div>
                )}
                {how?.state === "gone" && (
                  <p role="status" className="mt-2.5">
                    {how.waits ? "It waits for somebody's yes." : "It's on its way."}{" "}
                    <button type="button" className={text} onClick={() => (onClose(), look.app(c))}>
                      Follow it
                    </button>
                  </p>
                )}
              </div>
            </li>
          );
        })}
      </ul>
    </Dialog>
  );
}
