import { Check, Copy, ExternalLink, MoreHorizontal, X } from "lucide-react";
import { useNarrow } from "@/lib/use-narrow";
import { useModal } from "../use-modal";
import { Suspense, useEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { Link } from "@/components/link";
import { KIND_BLURB, KIND_LABEL, metered, monthOf, projectMonth, tenantKey, usd, type ResourceView } from "@/lib/workspace-resources";
import type { Staged } from "@/lib/workspace-store";
import type { ResourceKind } from "@/lib/workspace-api";
import { SkeletonList } from "../loading";
import { onDemand } from "../on-demand";
import { KindTile } from "./kind";
import { copyPlain } from "@/lib/clipboard";
import { Label, Rows } from "./sheet-rows";

/**
 * The sheet that slides in over the canvas's right side for the selected card: a resource's
 * address, figures and facts, its spend this month, the way to its product's page; a staged
 * resource's settings before Deploy makes it; or (`wide`) the project's secrets, edited there.
 */
export function Inspector({
  open,
  wide = false,
  roomy = false,
  hug = false,
  onClose,
  children,
}: {
  open: boolean;
  /** Room for an editor (the project's secrets), not a summary. */
  wide?: boolean;
  /** Room for a list to pick from and a short form (New service). */
  roomy?: boolean;
  /** A summary (a resource, a staged one): the sheet ends where its content does, not at the canvas's foot. */
  hug?: boolean;
  onClose: () => void;
  children: ReactNode;
}) {
  const el = useRef<HTMLElement>(null);
  // While it slides away it keeps the shape it had: what it showed is gone by then.
  const shape = useRef(hug);
  if (open) shape.current = hug;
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
      className={`absolute top-2 right-2 z-20 flex max-w-[calc(100%-1rem)] flex-col max-sm:left-2 max-sm:w-auto overflow-hidden ${shape.current ? "max-h-[calc(100%-1rem)] min-h-24" : "bottom-2"} rounded-xl border border-line-2 bg-sheet shadow-sheet inset-shadow-highlight transition-[translate,width] duration-300 ease-drawer motion-reduce:transition-none ${wide ? "w-[760px]" : roomy ? "w-[460px]" : "w-[340px]"} ${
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

/**
 * A sheet whose code is still on its way (an on-demand sheet's fallback): its own head, so the
 * panel says what's opening and closes, then rows. A slow connection never shows a blank panel.
 */
export function SheetLoading({ kind, title, sub, onClose }: { kind: ResourceKind; title: string; sub: ReactNode; onClose: () => void }) {
  return (
    <>
      <Head tile={<KindTile kind={kind} size={30} />} title={title} sub={sub} onClose={onClose} />
      <div aria-busy="true" className="border-t border-line p-3">
        <SkeletonList rows={4} />
      </div>
    </>
  );
}

export function Head({ tile, title, sub, actions, onClose }: { tile: ReactNode; title: string; sub: ReactNode; actions?: ReactNode; onClose: () => void }) {
  return (
    <div className="flex items-center gap-2.5 px-3 pt-3 pb-2.5">
      {tile}
      <div className="min-w-0 flex-1 leading-tight">
        <div title={title} className="truncate text-[14px] font-semibold tracking-[-0.025em]">{title}</div>
        <div className="mt-0.5 flex items-center gap-1.5 truncate text-[11px] text-muted">{sub}</div>
      </div>
      {actions}
      <button onClick={onClose} aria-label="Close" className="grid size-6 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg">
        <X className="size-3.5" />
      </button>
    </div>
  );
}

export function Tabs<T extends string>({ tabs, value, onChange }: { tabs: readonly T[]; value: T; onChange: (t: T) => void }) {
  return (
    <div className="flex gap-1 border-b border-line px-2">
      {tabs.map((t) => (
        <button
          key={t}
          onClick={() => onChange(t)}
          className={`relative px-1.5 pt-1 pb-2 text-[12px] transition-colors ${value === t ? "text-fg" : "text-muted hover:text-fg"}`}
        >
          {t}
          <span
            className={`absolute inset-x-1 -bottom-px h-[1.5px] rounded-full bg-fg transition-opacity duration-150 ${value === t ? "opacity-100" : "opacity-0"}`}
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
 * A tasks tenant the dashboard can't show (its API takes only its own keys, never a person's
 * session): a key for it, made here and shown once, wrapped whole (never in a tooltip).
 */
function TenantKey({ tenant }: { tenant: string }) {
  const [token, setToken] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const make = () => {
    setBusy(true);
    setError(null);
    tenantKey(tenant).then(
      (k) => (setToken(k.token), setBusy(false)),
      (e) => (setError(e instanceof Error ? e.message : String(e)), setBusy(false)),
    );
  };
  return (
    <div className="mt-3 rounded-lg border border-line-2 bg-raised p-2.5 inset-shadow-highlight">
      {token ? (
        <>
          <p className="text-[11.5px] text-muted">
            Shown once: copy it now. Requests to <code className="font-mono">/t/{tenant}/v1/tasks</code> send it as <code className="font-mono">Authorization: Bearer</code>.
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
          <p className="min-w-0 flex-1 text-[11.5px] text-muted">The tasks page is the default tenant's. This one's API takes its own keys.</p>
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

export function ResourceSheet({
  view,
  spent,
  links = [],
  onOpen,
  onClose,
  onRemove,
}: {
  view: ResourceView;
  spent: number | null | undefined;
  /** The cards it's joined to on the canvas (a service and its databases). */
  links?: ResourceView[];
  /** Opens one of them. */
  onOpen?: (v: ResourceView) => void;
  onClose: () => void;
  onRemove?: () => void;
}) {
  const month = monthOf(new Date());
  // What the figures already say isn't said again under them.
  const facts = view.facts.filter(([k]) => !view.stats.some(([s]) => s === k));
  const dot = (v: ResourceView) => (v.state === "online" ? "bg-ok" : v.state === "missing" || v.state === "failed" ? "bg-danger" : v.state === "starting" ? "bg-accent" : "bg-subtle");
  return (
    <>
      <Head
        tile={<KindTile kind={view.kind} size={30} />}
        title={view.name}
        sub={
          <>
            <i className={`size-1.5 shrink-0 rounded-full ${dot(view)}`} />
            {view.stateLabel} · {KIND_LABEL[view.kind]}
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
                <span aria-hidden className="grid size-6 place-items-center rounded-md text-muted">
                  <MoreHorizontal className="size-3.5" />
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
            {KIND_LABEL[view.kind]} <span className="font-mono text-fg">{view.ref}</span> isn't there any more. It was deleted outside this project.
          </p>
        ) : (
          <>
            {view.kind === "service" && view.href && (view.state === "starting" || view.deployFailed) && (
              <Link
                href={view.href}
                className="mb-3 flex items-center gap-2 rounded-lg border border-line-2 bg-raised px-2.5 py-2 text-[12px] inset-shadow-highlight transition-colors hover:border-line-3"
              >
                <i className={`size-1.5 shrink-0 rounded-full ${view.state === "starting" ? "pulse-dot bg-accent" : "bg-danger"}`} />
                <span className="min-w-0 flex-1 truncate">{view.state === "starting" ? `${view.stateLabel} this card follows it` : view.deployFailed === "live" ? "The last deploy failed; the one before keeps serving" : "The deploy failed: its log says why"}</span>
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
              <div className="mt-2 rounded-lg border border-line-2 bg-raised px-2.5 pt-2 pb-2.5 inset-shadow-highlight" title={spent === null ? undefined : "The projection carries this month's rate to its end. Idle time costs nothing: it scales to zero."}>
                <div className="flex items-baseline gap-2">
                  <span className="text-[10.5px] text-subtle">{month.label}</span>
                  {spent == null ? (
                    <span className="ml-auto text-[11px] text-subtle">{spent === null ? "couldn't be read just now" : "—"}</span>
                  ) : (
                    <>
                      <span className="font-mono text-[12.5px] font-semibold tracking-[-0.01em]">{usd(spent)}</span>
                      <span className="ml-auto font-mono text-[11px] text-muted">≈ {usd(projectMonth(spent, month))} by {month.end}</span>
                    </>
                  )}
                </div>
                {/* How far the month is: what the projection is carried over. */}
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
            {view.kind === "tasks" && !view.href && <TenantKey tenant={view.ref} />}
            {links.length > 0 && (
              <>
                <Label>{view.kind === "service" ? "Uses" : "Used by"}</Label>
                <div className="-mx-1 flex flex-col">
                  {links.map((l) => (
                    <button key={`${l.kind}:${l.ref}`} type="button" onClick={() => onOpen?.(l)} className="flex items-center gap-2 rounded-md px-1 py-1 text-left transition-colors hover:bg-fg/[0.05]">
                      <KindTile kind={l.kind} size={22} />
                      <span className="min-w-0 flex-1 truncate text-[12px] font-medium">{l.name}</span>
                      <span className="flex shrink-0 items-center gap-1.5 text-[11px] text-muted">
                        <i className={`size-1.5 rounded-full ${dot(l)}`} />
                        {l.stateLabel}
                      </span>
                    </button>
                  ))}
                </div>
              </>
            )}
          </>
        )}
      </div>
    </>
  );
}

export function Stat({ label, value, note }: { label: string; value: string; note: string }) {
  return (
    <div className="rounded-lg border border-line-2 bg-raised px-2.5 py-2 inset-shadow-highlight">
      <div className="text-[11px] text-subtle">{label}</div>
      <div className="mt-0.5 font-mono text-[15px] font-semibold tracking-[-0.03em]">{value}</div>
      <div className="font-mono text-[10px] text-subtle">{note}</div>
    </div>
  );
}

export function StagedSheet({
  staged,
  linked,
  onClose,
  onRename,
  onRemove,
  onDeploy,
}: {
  staged: Staged;
  /** The service it's linked to once made (it was asked for from that card). */
  linked?: string;
  onClose: () => void;
  onRename: (name: string) => void;
  onRemove: () => void;
  onDeploy: () => void;
}) {
  const busy = staged.phase === "creating";
  return (
    <>
      <Head
        tile={<KindTile kind={staged.kind} size={30} />}
        title={`New ${KIND_LABEL[staged.kind]}`}
        sub={
          <>
            <i className={`size-1.5 rounded-full ${busy ? "pulse-dot bg-accent" : staged.phase === "failed" ? "bg-danger" : "shadow-[inset_0_0_0_1.25px_var(--accent)]"}`} />
            {busy ? "Creating" : staged.phase === "failed" ? "It wasn't made" : "Not made yet"} · {KIND_BLURB[staged.kind]}
          </>
        }
        onClose={onClose}
      />
      <div className="rise min-h-0 flex-1 overflow-y-auto border-t border-line p-3">
        {staged.error && <p className="mb-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[11.5px] text-danger">{staged.error}</p>}
        <Label>Name</Label>
        <input
          // Named for them; typing replaces it, Enter makes it.
          autoFocus
          onFocus={(e) => e.currentTarget.select()}
          onKeyDown={(e) => e.key === "Enter" && !busy && staged.name && (e.preventDefault(), onDeploy())}
          value={staged.name}
          disabled={busy}
          onChange={(e) => onRename(e.target.value.toLowerCase())}
          aria-label="Name"
          spellCheck={false}
          className="h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12px] outline-none focus:border-accent/60"
        />
        <p className="mt-2 text-[11.5px] leading-relaxed text-muted">
          Serverless: it scales to zero when idle, and you pay for what it uses.{linked ? ` Linked to ${linked} as soon as it's made.` : ""}
        </p>
      </div>
      <div className="flex items-center gap-2 border-t border-line px-3 py-2">
        <span className="mr-auto text-[11px] text-subtle max-sm:hidden">↵ creates it</span>
        <button onClick={onRemove} className="rounded-md px-2 py-1 text-[11.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
          Remove
        </button>
        <button onClick={onDeploy} disabled={busy || !staged.name} className="h-7 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-50">
          {busy ? "Creating…" : "Create"}
        </button>
      </div>
    </>
  );
}
