import { Check, Copy, ExternalLink, MoreHorizontal, X } from "lucide-react";
import { useNarrow } from "@/lib/use-narrow";
import { useModal } from "../use-modal";
import { Suspense, useEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { Link } from "@/components/link";
import { KIND_LABEL, metered, monthOf, resourceKey, usd, type ResourceView } from "@/lib/workspace-resources";
import { call } from "@/lib/roll-api";
import type { ApiKey } from "@/lib/tasks-api";
import { onDemand } from "../on-demand";
import { KindTile } from "./kind";
import { copyPlain } from "@/lib/clipboard";
import { Label, Rows } from "./sheet-rows";

/** How big it is: as what it shows, but a preview's goes down to the foot. */
const SHAPE = {
  wide: "max-h-[calc(100%-1rem)] min-h-[min(460px,calc(100%-1rem))] w-[760px]",
  peek: "bottom-2 w-[522px]",
  summary: "max-h-[calc(100%-1rem)] min-h-24 w-[340px]",
};

/**
 * The sheet that slides in over the canvas's right side for the selected card, as tall as what it
 * shows: a resource's address and figures, a preview (`peek`), or (`wide`) the project's secrets,
 * edited there. What isn't made yet is made in a popup (`make-popup.tsx`).
 */
export function Inspector({
  open,
  wide = false,
  peek = false,
  onClose,
  children,
}: {
  open: boolean;
  /** Room for an editor (the project's secrets), not a summary. */
  wide?: boolean;
  /** Room to look inside a preview. */
  peek?: boolean;
  onClose: () => void;
  children: ReactNode;
}) {
  const el = useRef<HTMLElement>(null);
  // While it slides away it keeps the shape it had: what it showed is gone by then.
  const shape = useRef<keyof typeof SHAPE>("summary");
  if (open) shape.current = wide ? "wide" : peek ? "peek" : "summary";
  const close = useRef(onClose);
  close.current = onClose;
  // Escape closes it from wherever the keyboard is: the card that opened it keeps the focus, not the panel.
  useEffect(() => {
    if (!open) return;
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      const from = e.target as HTMLElement | null;
      // A field being typed in, a dialog and a menu have their own Escape: anywhere outside the panel, and in
      // the editor (its form closes itself first; the panel closes on the next).
      if ((wide || !el.current?.contains(from)) && from?.closest?.("input, textarea, select, [contenteditable], [role=dialog], [role=menu]")) return;
      close.current();
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, [open, wide]);
  // On a phone the sheet covers the page: a modal dialog there (focus in and kept, given back).
  const narrow = useNarrow();
  return (
    <aside
      ref={el}
      data-panel
      aria-hidden={!open}
      tabIndex={-1}
      {...(narrow && open ? { role: "dialog", "aria-modal": true } : {})}
      className={`absolute top-2 right-2 z-20 flex max-w-[calc(100%-1rem)] flex-col max-sm:left-2 max-sm:w-auto overflow-hidden outline-none ${SHAPE[shape.current]} rounded-xl border border-line-2 bg-sheet shadow-sheet inset-shadow-highlight transition-[translate,width] duration-300 ease-drawer motion-reduce:transition-none ${
        open ? "translate-x-0" : "pointer-events-none translate-x-[calc(100%+1rem)]"
      }`}
    >
      {narrow && open && <ModalKeys panel={el} onClose={() => close.current()} />}
      {children}
    </aside>
  );
}

/** The phone's sheet's keyboard while it's open (`useModal`). */
function ModalKeys({ panel, onClose }: { panel: RefObject<HTMLElement | null>; onClose: () => void }) {
  useModal(panel, onClose);
  return null;
}

export function Head({ tile, title, sub, actions, small, onClose }: { tile: ReactNode; title: string; sub: ReactNode; actions?: ReactNode; small?: boolean; onClose: () => void }) {
  return (
    <div className={`flex items-center ${small ? "gap-2.5 px-3 pt-3 pb-2.5" : "gap-3 px-5 pt-5 pb-4"}`}>
      {tile}
      <div className="min-w-0 flex-1 leading-tight">
        <div title={title} className={`truncate font-semibold ${small ? "text-[14px] tracking-[-0.025em]" : "text-[17px] tracking-[-0.035em]"}`}>{title}</div>
        <div className={`flex items-center gap-1.5 truncate text-muted ${small ? "mt-0.5 text-[11px]" : "mt-1 text-[13px]"}`}>{sub}</div>
      </div>
      {actions}
      <button onClick={onClose} aria-label="Close" className={`grid shrink-0 place-items-center text-muted hover:bg-fg/[0.06] hover:text-fg ${small ? "size-6 rounded-md" : "size-8 rounded-lg"}`}>
        <X className={small ? "size-3.5" : "size-4"} />
      </button>
    </div>
  );
}

export function Tabs<T extends string>({ tabs, value, onChange }: { tabs: readonly T[]; value: T; onChange: (t: T) => void }) {
  return (
    <div className="scroll-fade-x flex shrink-0 gap-0.5 overflow-x-auto border-b border-line-2 px-3 [scrollbar-width:none]">
      {tabs.map((t) => (
        <button
          key={t}
          onClick={() => onChange(t)}
          className={`relative h-9 shrink-0 px-2 text-[13px] transition-colors ${value === t ? "font-medium text-fg" : "text-muted hover:text-fg"}`}
        >
          {t}
          <span
            className={`absolute inset-x-2 bottom-0 h-0.5 rounded-full bg-fg transition-opacity duration-150 ${value === t ? "opacity-100" : "opacity-0"}`}
          />
        </button>
      ))}
    </div>
  );
}

// A sheet's labels and key-value rows: their own module, so a sheet elsewhere (a build plan) uses
// them without loading the Inspector.
export { Label, Rows };

/**
 * A Tasks server the old page doesn't show, which is the default one's: a key for its API, made here
 * and shown once, wrapped whole (never in a tooltip).
 */
function ServerKey({ path }: { path: string }) {
  const [token, setToken] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const make = () => {
    setBusy(true);
    setError(null);
    call<ApiKey & { token: string }>("POST", `${path}/api-keys`, { name: `dashboard ${new Date().toISOString().slice(0, 10)}` }).then(
      (k) => (setToken(k.token), setBusy(false)),
      (e) => (setError(e instanceof Error ? e.message : String(e)), setBusy(false)),
    );
  };
  return (
    <div className="mt-3 rounded-lg border border-line-2 bg-raised p-2.5 inset-shadow-highlight">
      {token ? (
        <>
          <p className="text-[11.5px] text-muted">
            Shown once: copy it now. Requests to <code className="font-mono">{path}</code> send it as <code className="font-mono">Authorization: Bearer</code>.
          </p>
          <div className="mt-2 flex items-start gap-2">
            <code className="min-w-0 flex-1 break-all font-mono text-[11.5px]">{token}</code>
            <button
              onClick={() => void copyPlain(token).then(() => setCopied(true), () => {})}
              aria-label="Copy the key"
              className="grid size-6 shrink-0 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg"
            >
              {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
            </button>
          </div>
        </>
      ) : (
        <div className="flex items-center gap-3">
          <p className="min-w-0 flex-1 text-[11.5px] text-muted">The Tasks page is the default server's. Your code reaches this one with a key of its own.</p>
          <button
            onClick={make}
            disabled={busy}
            className="flex h-6 shrink-0 items-center rounded-md border border-line-2 bg-raised px-2 text-[11px] text-muted inset-shadow-highlight hover:border-line-3 hover:text-fg disabled:opacity-50"
          >
            {busy ? "Making…" : "Make an API key"}
          </button>
        </div>
      )}
      {error && <p className="mt-2 text-[11.5px] text-danger">{error}</p>}
    </div>
  );
}

/** A sheet's More menu (resource-menu.tsx), loaded with the canvas's other on-demand parts. */
export const ResourceMenu = onDemand(() => import("./resource-menu").then((m) => m.ResourceMenu));

export function CopyField({ shown, value }: { shown: string; value: string }) {
  const [done, setDone] = useState(false);
  return (
    <div className="flex items-center gap-2 rounded-lg border border-line-2 bg-raised py-1.5 pr-1.5 pl-2.5 inset-shadow-highlight">
      <span className="min-w-0 flex-1 truncate font-mono text-[11px]">{shown}</span>
      <button
        onClick={() =>
          copyPlain(value).then(() => {
            setDone(true);
            setTimeout(() => setDone(false), 1200);
          }, () => {})
        }
        aria-label="Copy"
        className="grid size-6 shrink-0 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg"
      >
        {done ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
      </button>
    </div>
  );
}

/** What a card says when it's opened: how to reach it, its figures, the month so far and what it's joined to. Nothing stored in it. */
export function ResourceSheet({
  view,
  spent,
  links = [],
  admin,
  onOpen,
  onClose,
  onRemove,
}: {
  view: ResourceView;
  spent: number | null | undefined;
  /** The cards it's joined to on the canvas (a service and its databases). */
  links?: ResourceView[];
  /** They may make a key that signs in to it. */
  admin?: boolean;
  /** Opens one of them. */
  onOpen?: (v: ResourceView) => void;
  onClose: () => void;
  onRemove?: () => void;
}) {
  const month = monthOf(new Date());
  // What the figures already say isn't said again under them.
  const facts = view.facts.filter(([k]) => !view.stats.some(([s]) => s === k));
  // What it asks, and what asks it. The code an app is made from is something it uses.
  const uses = links.filter((l) => view.uses?.includes(resourceKey(l)) || `repo:${view.builds}` === resourceKey(l));
  const dot = (v: ResourceView) => (v.look && v.look.tone !== "good" ? { bad: "bg-danger", busy: "bg-accent", quiet: "bg-subtle" }[v.look.tone] : v.state === "online" ? "bg-ok" : (v.state === "missing" && v.over) || v.state === "failed" ? "bg-danger" : v.state === "starting" ? "bg-accent" : "bg-subtle");
  return (
    <>
      <Head
        small
        tile={<KindTile kind={view.kind} size={30} />}
        title={view.name}
        sub={
          <>
            <i className={`size-1.5 shrink-0 rounded-full ${dot(view)}`} />
            <span className="truncate">{view.stateLabel}</span> <span className="shrink-0">· {KIND_LABEL[view.kind]}</span>
          </>
        }
        actions={
          <>
            {view.state !== "missing" && view.href && (
              <Link
                href={view.href}
                className="flex h-6 items-center gap-1 rounded-md border border-line-2 bg-raised px-2 text-[11px] text-muted inset-shadow-highlight hover:border-line-3 hover:text-fg"
              >
                Open <ExternalLink className="size-3.5" />
              </Link>
            )}
            {/* The same button, inert, for the moment before the menu's code is here. */}
            <Suspense
              fallback={
                <span aria-hidden className="grid size-7 place-items-center rounded-md text-muted">
                  <MoreHorizontal className="size-4" />
                </span>
              }
            >
              <ResourceMenu view={view} onRemove={onRemove} />
            </Suspense>
          </>
        }
        onClose={onClose}
      />
      <div className="rise min-h-0 flex-1 overflow-y-auto border-t border-line p-3 [scrollbar-width:none]">
        {view.state === "missing" ? (
          <p className="text-[12px] leading-relaxed text-muted">
            {view.over ? "It was deleted, so its card stands for nothing any more." : "It was deleted, or you can't see it."} Here it was <span className="font-mono text-fg">{view.ref}</span>.{view.over && onRemove && " Take its card off with the menu above."}
          </p>
        ) : view.state === "off" ? (
          <p className="text-[12px] leading-relaxed text-muted">{view.sub}, so nothing about it can be shown.</p>
        ) : (
          <>
            {view.kind === "service" && view.href && (view.state === "starting" || view.deployFailed) && (
              <Link
                href={view.href}
                className="mb-3 flex items-center gap-2 rounded-lg border border-line-2 bg-raised px-2.5 py-2 text-[12px] inset-shadow-highlight transition-colors hover:border-line-3"
              >
                <i className={`size-1.5 shrink-0 rounded-full ${view.state === "starting" ? "pulse-dot bg-accent" : "bg-danger"}`} />
                <span className="min-w-0 flex-1 truncate">{view.state === "starting" ? `${view.stateLabel} This card follows it.` : view.deployFailed === "live" ? "The last deploy failed. The one before it is still serving." : "The deploy failed. Its log says why."}</span>
                <span className="shrink-0 text-accent">{view.state === "starting" ? "Follow the build" : "Open the log"}</span>
              </Link>
            )}
            {view.connect && <CopyField shown={view.connect} value={view.copy ?? view.connect} />}
            {view.stats.length > 0 && (
              // One strip, not a box a figure: they're read together.
              <div className={`grid divide-x divide-line rounded-lg border border-line-2 bg-raised inset-shadow-highlight ${view.connect ? "mt-2" : ""}`} style={{ gridTemplateColumns: `repeat(${view.stats.length}, minmax(0, 1fr))` }}>
                {view.stats.map(([k, v]) => (
                  <div key={k} className="min-w-0 px-2.5 py-2">
                    <div className="truncate text-[10.5px] text-subtle">{k}</div>
                    <div title={v} className="mt-0.5 truncate font-mono text-[12.5px] font-medium tracking-[-0.01em]">{v}</div>
                  </div>
                ))}
              </div>
            )}
            {metered(view.kind) && (
              <div className="mt-2 rounded-lg border border-line-2 bg-raised px-2.5 pt-2 pb-2.5 inset-shadow-highlight" title={spent === null ? undefined : "Idle time costs nothing: it scales to zero."}>
                <div className="flex items-baseline gap-2">
                  <span className="text-[10.5px] text-subtle">{month.label}</span>
                  {spent == null ? (
                    <span className="ml-auto text-[11px] text-subtle">{spent === null ? "couldn't be read just now" : "—"}</span>
                  ) : (
                    <span className="ml-auto font-mono text-[12.5px] font-semibold tracking-[-0.01em]">{usd(spent)}</span>
                  )}
                </div>
                {/* How far the month is. */}
                <div className="mt-2 h-[3px] overflow-hidden rounded-full bg-fg/[0.08]" role="img" aria-label={`Day ${month.elapsed} of ${month.days}`}>
                  <div className="h-full rounded-full bg-fg/50" style={{ width: `${Math.min(100, (month.elapsed / month.days) * 100)}%` }} />
                </div>
              </div>
            )}
            {facts.length > 0 && (
              <dl className="mt-3 px-0.5">
                {facts.map(([k, v]) => (
                  <div key={k} className="flex items-baseline gap-3 py-[3px]">
                    <dt className="w-24 shrink-0 text-[11.5px] text-subtle">{k}</dt>
                    <dd className="min-w-0 flex-1 truncate text-right font-mono text-[11.5px] text-soft">{v}</dd>
                  </div>
                ))}
              </dl>
            )}
            {view.kind === "tasks" && !view.href && admin && <ServerKey path={view.sub} />}
            {([["Uses", uses], ["Used by", links.filter((l) => !uses.includes(l))]] as const).map(
              ([label, all]) =>
                all.length > 0 && (
                  <section key={label} aria-label={label}>
                    <h3 className="mt-3 mb-1.5 text-[11px] font-medium text-subtle">{label}</h3>
                    <div className="-mx-1 flex flex-col">
                      {all.map((l) => (
                        <button key={`${l.kind}:${l.ref}`} type="button" onClick={() => onOpen?.(l)} className="flex items-center gap-2 rounded-md px-1 py-1 text-left transition-colors hover:bg-fg/[0.05]">
                          <KindTile kind={l.kind} size={22} />
                          <span className="min-w-0 flex-1 truncate text-[12px] font-medium">{l.name}</span>
                          <span className="flex min-w-0 max-w-[60%] items-center gap-1.5 text-[11px] text-muted">
                            <i className={`size-1.5 shrink-0 rounded-full ${dot(l)}`} />
                            <span className="truncate">{l.stateLabel}</span>
                          </span>
                        </button>
                      ))}
                    </div>
                  </section>
                ),
            )}
          </>
        )}
      </div>
    </>
  );
}

export function Stat({ label, value, note }: { label: string; value: string; note: string }) {
  return (
    <div className="rounded-lg border border-line-2 bg-raised px-3.5 py-3 inset-shadow-highlight">
      <div className="text-[19px] leading-tight font-semibold tracking-[-0.04em] tabular-nums">{value}</div>
      <div className="mt-1 text-[12.5px] text-muted">{label}</div>
      <div className="text-[12.5px] text-subtle">{note}</div>
    </div>
  );
}
