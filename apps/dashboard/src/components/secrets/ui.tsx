import { AtSign, BadgeCheck, Braces, Check, Clock, Copy, CornerDownRight, Eye, EyeOff, Import as ImportIcon, Link2, MessageSquare, Timer, User } from "lucide-react";
import { useReducedMotion } from "@roll/brand";
import { agoMs } from "@/lib/time";
import { useWorkspace } from "@/lib/workspace-store";
import { useCallback, useEffect, useId, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { ROLL_API } from "@/lib/roll-api";
import type { AuditEntry, Cell, Link, Problem, Secret, Totp } from "@/lib/secrets-api";
import { KIND_ICON } from "../workspace/kind";
import type { ResourceKind } from "@/lib/workspace-api";
import { useInstallLine } from "@/lib/install-line";
import { useActorLabel } from "./people";
import { CLIPBOARD_MS, copySecret } from "@/lib/clipboard";

export { CLIPBOARD_MS, copySecret };

/** The Secrets surface's controls, on the dashboard frame's tokens (docs/code/agents-design.md). */
export const button =
  "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-[border-color,scale] duration-150 hover:border-line-3 active:scale-[0.97] disabled:pointer-events-none disabled:opacity-40 motion-reduce:transition-none";
export const primary =
  "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg shadow-card inset-shadow-highlight transition-[opacity,scale] duration-150 hover:opacity-90 active:scale-[0.97] disabled:pointer-events-none disabled:opacity-40 motion-reduce:transition-none";
export const ghost =
  "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12px] text-muted transition-colors duration-150 hover:bg-fg/[0.05] hover:text-fg disabled:pointer-events-none disabled:opacity-40";
export const dangerButton =
  "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md border border-danger/50 px-2.5 text-[12px] text-danger transition-colors hover:bg-danger/10 disabled:pointer-events-none disabled:opacity-40";
export const iconButton =
  "grid size-6 shrink-0 place-items-center rounded-md text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg disabled:pointer-events-none disabled:opacity-40";
export const field =
  "h-8 w-full min-w-0 rounded-md border border-line-2 bg-panel-2 px-2.5 text-[12.5px] text-fg outline-none transition-colors placeholder:text-subtle focus:border-accent/60";
/** A field with its own width (`w-40`): `field` without `w-full`, which would win. */
export const sized = field.replace(" w-full", "");
/** A multi-line field: `field` without the fixed height, which would win over `rows`. */
export const textareaField = field.replace("h-8 ", "h-auto py-1.5 ");
export const label = "mb-1 block text-[11px] font-medium text-subtle";

export const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Saves `text` as a file the browser downloads (an export). */
export function saveText(name: string, text: string, type = "text/plain") {
  const url = URL.createObjectURL(new Blob([text], { type }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}

/** What a load is: its data, its error, and a way to load it again. */
export function useLoad<T>(load: () => Promise<T>, deps: unknown[]) {
  const [state, setState] = useState<{ data: T | null; error: string | null; loading: boolean }>({ data: null, error: null, loading: true });
  const seq = useRef(0);
  const read = useCallback((quiet: boolean) => {
    const n = ++seq.current;
    if (!quiet) setState((s) => ({ ...s, loading: true }));
    load().then(
      (data) => n === seq.current && setState({ data, error: null, loading: false }),
      (e) => n === seq.current && setState((s) => ({ data: s.data, error: errorText(e), loading: false })),
    );
  }, deps);
  const reload = useCallback(() => read(false), [read]);
  /** Read it again behind what's shown (no loading state): a refresh nobody asked for. */
  const refresh = useCallback(() => read(true), [read]);
  useEffect(() => {
    reload();
    return () => {
      seq.current++;
    };
  }, [reload]);
  const set = (data: T) => setState({ data, error: null, loading: false });
  return { ...state, reload, refresh, set };
}

/** How many rows a long list mounts at first, and adds each time its end nears the view. */
export const ROW_PAGE = 200;

/**
 * A long list's rows, mounted a page at a time (thousands of keys): `ROW_PAGE` at first, a page
 * more each time `sentinel` (put after the rows) comes within 1,000px of its scroller's view, and
 * at least `upTo` (a row to scroll to). Back to one page when `reset` changes (a new filter), never
 * on a reload, so a write doesn't move the list under the pointer. Mounted rows keep
 * `content-visibility: auto` (`offscreenRow`), so those out of view cost no layout or paint.
 */
export function useRowWindow(total: number, reset: string, upTo = 0) {
  const [state, setState] = useState({ reset, limit: ROW_PAGE });
  const limit = Math.max(state.reset === reset ? state.limit : ROW_PAGE, upTo + 1);
  const sentinel = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const el = sentinel.current;
    if (!el || limit >= total) return;
    // The nearest vertical scroller is the root: a margin on the viewport alone stops at its clip.
    // Not one that only scrolls sideways (the grid's), whose `overflow-y` computes to `auto` too.
    let root: HTMLElement | null = el.parentElement;
    while (root && !(/(auto|scroll)/.test(getComputedStyle(root).overflowY) && root.scrollHeight > root.clientHeight)) root = root.parentElement;
    const io = new IntersectionObserver((es) => es.some((e) => e.isIntersecting) && setState({ reset, limit: limit + ROW_PAGE }), { root, rootMargin: "1000px 0px" });
    io.observe(el);
    return () => io.disconnect();
  }, [limit, total, reset]);
  return { limit, sentinel: limit < total ? <div ref={sentinel} aria-hidden className="h-px" /> : null };
}

/** A list row the browser may skip laying out and painting while it's out of view (its last size kept). */
export const offscreenRow = "[content-visibility:auto] [contain-intrinsic-size:auto_36px]";

/** An API error where it happened, never swallowed; dismissable when `onDismiss` is given. */
export function ErrorNote({ error, onDismiss, className = "" }: { error: string | null; onDismiss?: () => void; className?: string }) {
  if (!error) return null;
  return (
    <div role="alert" className={`fade-in flex items-start gap-2 rounded-lg border border-danger/40 bg-danger/[0.07] px-3 py-2 text-[12px] text-danger ${className}`}>
      <span className="min-w-0 flex-1 break-words">{error}</span>
      {onDismiss && (
        <button onClick={onDismiss} className="shrink-0 text-danger/70 hover:text-danger" aria-label="Dismiss">
          ×
        </button>
      )}
    </div>
  );
}

/** Warnings from a write (a reference to a key that doesn't exist, a cycle) or a read's problems. */
export function Warnings({ items, className = "" }: { items: string[]; className?: string }) {
  if (!items.length) return null;
  return (
    <ul className={`fade-in space-y-0.5 rounded-lg border border-line-2 bg-panel-2 px-3 py-2 text-[11.5px] text-soft ${className}`}>
      {items.map((w) => (
        <li key={w} className="flex gap-1.5">
          <Braces className="mt-0.5 size-3.5 shrink-0 text-muted" />
          {w}
        </li>
      ))}
    </ul>
  );
}

const still = () => () => {};

/**
 * How the CLI signs in to this roll, before an empty state's CLI lines: `roll login` with the API
 * as this browser reaches it (relative to the page's origin); later commands go to the last
 * login's roll. None on the server, which has no origin.
 */
function useCliLogin(): string[] {
  const api = useSyncExternalStore(still, () => new URL(ROLL_API, window.location.origin).href.replace(/\/$/, ""), () => null);
  return api ? [`roll login ${api}`] : [];
}

/**
 * An empty state that teaches: what goes here, and the CLI way to do it. The CLI lines start with
 * how to install roll (`install`), then signing in to this roll (`login`).
 */
export function Teach({ title, children, cli, install = false, login = false }: { title: string; children: ReactNode; cli?: string[]; install?: boolean; login?: boolean }) {
  const installLine = useInstallLine();
  const signIn = useCliLogin();
  if (cli) cli = [...(install ? [installLine] : []), ...(login ? signIn : []), ...cli];
  return (
    <div className="rise mx-auto w-full max-w-[520px] px-4 py-14 text-center">
      <h2 className="text-[18px] font-semibold tracking-[-0.045em]">{title}</h2>
      <div data-prose className="mt-1.5 text-[12.5px] text-muted">{children}</div>
      {cli && (
        // Commands wrap rather than run off a phone's edge; a wrapped command's rest is indented under
        // it, so it never reads as the next command.
        <pre className="mt-4 rounded-lg border border-line-2 bg-panel px-3 py-2.5 text-left font-mono text-[11.5px] leading-relaxed whitespace-pre-wrap text-soft [overflow-wrap:anywhere] inset-shadow-highlight">
          {cli.map((line, i) => (
            <span key={i} className="block pl-[2ch] -indent-[2ch]">
              {line}
            </span>
          ))}
        </pre>
      )}
    </div>
  );
}

export function ago(ms: number, now = Date.now()) {
  return agoMs(ms, now);
}

/** Until a time: "in 42m", "in 3d", or "expired". */
export function until(ms: number, now = Date.now()) {
  const s = Math.floor((ms - now) / 1000);
  if (s <= 0) return "expired";
  if (s < 3600) return `in ${Math.max(1, Math.round(s / 60))}m`;
  if (s < 86400) return `in ${Math.round(s / 3600)}h`;
  return `in ${Math.round(s / 86400)}d`;
}

export const stamp = (ms: number) =>
  new Date(ms).toLocaleString("en-US", { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit", hour12: false });

const MODE_HINT: Record<Link["mode"], string> = {
  live: "read from the resource on every resolve",
  managed: "a credential roll issued, rotatable",
  dynamic: "a fresh short-lived credential on every resolve",
};

/** A link as a quiet chip: the resource kind's icon, the resource, the field and the mode. */
export function LinkChip({ link, name, compact = false }: { link: Link; name?: string; compact?: boolean }) {
  const Icon = KIND_ICON[link.kind as ResourceKind] ?? Link2;
  return (
    <span
      title={`Linked to ${link.kind} ${name ?? link.ref} · ${link.field} · ${link.mode}: ${MODE_HINT[link.mode]}`}
      className="inline-flex min-w-0 items-center gap-1 rounded-md border border-line-2 bg-panel-2 px-1.5 py-px text-[11px] text-soft"
    >
      <Icon className="size-3 shrink-0 text-muted" />
      {!compact && (
        <>
          <span className="truncate">{name ?? link.ref}</span>
          <span className="text-subtle">·</span>
          <span className="truncate font-mono text-[10.5px]">{link.field}</span>
        </>
      )}
      <span className={`shrink-0 font-mono text-[10px] ${link.mode === "live" ? "text-subtle" : "text-muted"}`}>{link.mode}</span>
    </span>
  );
}

/** Where a key comes from when it isn't the folder's own. */
/** Where an inherited key comes from; with `onOpen`, a button to that import (or the base). */
export function SourceMark({ source, onOpen }: { source: Secret["source"] | Cell["source"]; onOpen?: () => void }) {
  const ws = useWorkspace();
  const kind = typeof source === "string" ? source : source.kind;
  if (kind === "own") return null;
  const other = typeof source !== "string" && source.kind === "import" && source.project ? `${ws.projects.find((p) => p.id === source.project)?.name ?? source.project} · ` : "";
  const from = typeof source === "string" ? "" : source.kind === "import" ? `${other}${source.environment}${source.path === "/" ? "" : source.path}` : source.kind === "base" ? source.environment : "";
  const title = kind === "import" ? `Imported${from ? ` from ${from}` : ""}: read-only here` : `Inherited from the base environment${from ? ` ${from}` : ""}`;
  const body = (
    <>
      {kind === "import" ? <ImportIcon className="size-3.5 shrink-0" /> : <CornerDownRight className="size-3.5 shrink-0" />}
      <span className="truncate">{from || kind}</span>
    </>
  );
  return onOpen ? (
    <button type="button" onClick={onOpen} title={title} aria-label={kind === "import" ? `Show the import from ${from}` : `Open the base, ${from}`} className="inline-flex min-w-0 items-center gap-1 rounded text-[11px] text-subtle transition-colors hover:text-accent hover:underline">
      {body}
    </button>
  ) : (
    <span title={title} className="inline-flex min-w-0 items-center gap-1 text-[11px] text-subtle">
      {body}
    </span>
  );
}

export const RefMark = ({ refs }: { refs?: string[] }) => (
  <span title={refs?.length ? `References ${refs.join(", ")}` : "Has references"} className="inline-flex items-center text-muted">
    <Braces className="size-3.5" />
  </span>
);
export const PersonalMark = ({ title = "Your personal override replaces the shared value for you" }: { title?: string }) => (
  <span title={title} className="inline-flex items-center gap-0.5 text-[11px] text-accent">
    <User className="size-3.5" />
  </span>
);
export const CommentMark = ({ text }: { text?: string }) => (
  <span title={text || "Has a comment"} className="inline-flex items-center text-subtle">
    <MessageSquare className="size-3.5" />
  </span>
);
/** A value that stops working outside roll: quiet when far off, a count of days within two weeks, red once it has. */
export function ExpiryMark({ at, now = Date.now() }: { at: number; now?: number }) {
  const days = Math.ceil((at - now) / 86_400_000);
  const date = new Date(at).toISOString().slice(0, 10);
  if (at <= now)
    return (
      <span title={`Expired ${date}`} className="inline-flex shrink-0 items-center gap-0.5 font-mono text-[10.5px] text-danger">
        <Clock className="size-3.5" />
        expired
      </span>
    );
  return (
    <span title={`Expires ${date}`} className={`inline-flex shrink-0 items-center gap-0.5 font-mono text-[10.5px] ${days <= 14 ? "text-fg" : "text-subtle"}`}>
      <Clock className="size-3.5" />
      {days <= 14 && `${days}d`}
    </span>
  );
}

/**
 * Who did something, by name (`usr_…` and `token:…` looked up in the project's people; the id on
 * hover). `asOperator`: an admin account's session, acting with the operator's rights (an audit
 * row's `as_operator`), said on its own line so it never runs into the next column.
 */
export function ActorMark({ who, asOperator }: { who: string; asOperator?: boolean }) {
  const { text, title } = useActorLabel(who);
  const name = (
    <span className="inline-flex min-w-0 items-center gap-1" title={title}>
      {who.startsWith("usr_") ? <User className="size-3.5 shrink-0 text-faint" /> : <AtSign className="size-3.5 shrink-0 text-faint" />}
      <span className="truncate">{text}</span>
    </span>
  );
  if (!asOperator) return name;
  return (
    <span className="inline-flex min-w-0 flex-col">
      {name}
      <span className="pl-[18px] text-[10.5px] text-subtle" title="An admin account's session, acting with the operator's rights">
        as operator
      </span>
    </span>
  );
}

/** The approval that let a request through roll-access's gate (an `ask` approved, or a rule remembered for a while). */
export function ApprovalMark({ approval }: { approval: NonNullable<AuditEntry["approval"]> }) {
  const until = approval.until ? `, allowed until ${new Date(approval.until).toLocaleString()}` : ", this request only";
  return (
    <span className="inline-flex shrink-0 items-center gap-0.5 text-[10.5px] text-subtle" title={`Approved in ${approval.id}${until}`}>
      <BadgeCheck className="size-3.5" />
      approved{approval.by?.length ? ` by ${approval.by.join(", ")}` : ""}
    </span>
  );
}

/** Why a control is off: the caller's access here doesn't take it (the folder's `can`). */
export const notOffered = (what: string) => `Your access here doesn't include ${what}`;

/** How long a revealed value stays on screen. */
export const REVEAL_MS = 20_000;

/** Hides revealed values again (`hide`) `REVEAL_MS` after `shown` changes, and when the window loses focus or the tab hides. */
export function useMaskAgain(shown: unknown, hide: () => void) {
  const latest = useRef(hide);
  latest.current = hide;
  useEffect(() => {
    if (!shown) return;
    const go = () => latest.current();
    const timer = setTimeout(go, REVEAL_MS);
    const onVisibility = () => document.visibilityState === "hidden" && go();
    window.addEventListener("blur", go);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      clearTimeout(timer);
      window.removeEventListener("blur", go);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [shown]);
}

/**
 * A secret's value, masked until asked for. A click fetches it (an audited reveal) and shows it;
 * it masks again after `REVEAL_MS`, when the window loses focus or the tab hides, and when the
 * row goes. The value lives only in this component's state while it's shown. Copy fetches it
 * without showing it.
 */
export function Reveal({ load, may = true, className = "" }: { load: () => Promise<{ value: string; problems?: Problem[] }>; /** The caller may reveal here (the folder's `can`): else the value stays masked, its controls off, saying why. */ may?: boolean; className?: string }) {
  const [shown, setShown] = useState<{ value: string; problems: Problem[] } | null>(null);
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useMaskAgain(shown, () => setShown(null));

  const fetchValue = async () => {
    setBusy(true);
    setError(null);
    try {
      return await load();
    } catch (e) {
      setError(errorText(e));
      return null;
    } finally {
      setBusy(false);
    }
  };
  const toggle = async () => {
    if (shown) return setShown(null);
    const v = await fetchValue();
    if (v) setShown({ value: v.value, problems: v.problems ?? [] });
  };
  // The value is fetched inside the copy, so the browser still counts it as the click's.
  const copy = async () => {
    setError(null);
    try {
      await copySecret(
        shown?.value ??
          fetchValue().then((v) => {
            if (!v) throw new Error("no value");
            return v.value;
          }),
      );
    } catch {
      setError((e) => e ?? "Your browser didn't let roll copy.");
      return;
    }
    setCopied(true);
    setTimeout(() => setCopied(false), 1200);
  };

  // The value is text beside the toggle, never inside it: a button's `aria-label` is its whole
  // accessible name, so a value in its content is never read out. The toggle points at it
  // (`aria-describedby`), so a screen reader reads the value as the toggle says "Hide the value".
  const valueId = useId();
  const seconds = Math.round(CLIPBOARD_MS / 1000);
  if (!may) {
    const why = notOffered("revealing values");
    return (
      <span className={`flex min-w-0 items-start gap-1 ${className}`} title={why}>
        <span aria-hidden className="min-w-0 flex-1 overflow-hidden px-1 py-0.5 font-mono text-[12px] tracking-[0.12em] whitespace-nowrap text-faint">
          ••••••••••
        </span>
        <span className="sr-only">Value hidden. {why}.</span>
      </span>
    );
  }
  return (
    <span className={`group/reveal flex min-w-0 items-start gap-1 ${className}`}>
      {shown ? (
        <span id={valueId} data-revealed className="block max-h-40 min-w-0 flex-1 overflow-auto rounded px-1 py-0.5 font-mono text-[12px] break-all whitespace-pre-wrap text-fg">
          {shown.value === "" ? <span className="text-subtle italic">empty</span> : shown.value}
        </span>
      ) : (
        // The dots are a wider target for a pointer; the eye is the control.
        <button onClick={toggle} aria-hidden tabIndex={-1} className="min-h-6 min-w-0 flex-1 overflow-hidden rounded px-1 py-0.5 text-left font-mono text-[12px] whitespace-nowrap text-subtle transition-colors hover:bg-fg/[0.04]">
          {busy ? <span className="shimmer">revealing…</span> : <span className="tracking-[0.12em]">••••••••••</span>}
        </button>
      )}
      <button
        onClick={toggle}
        aria-label={shown ? "Hide the value" : "Reveal the value"}
        aria-expanded={!!shown}
        aria-busy={busy}
        aria-describedby={shown ? valueId : undefined}
        className={`${iconButton} shrink-0`}
        title={shown ? "Hide" : "Reveal (audited)"}
      >
        {shown ? <EyeOff className="size-3.5" /> : <Eye className="size-3.5" />}
      </button>
      <button onClick={copy} className={`${iconButton} shrink-0`} aria-label="Copy the value" title={copied ? "Copied: cleared from the clipboard after 90 s, or when you come back to this page after that" : "Copy (audited; cleared from the clipboard after 90 s, or when you come back to this page after that)"}>
        {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
      </button>
      {/* Said politely: the copy (its check icon alone says nothing to a screen reader) and what failed. Not `display: contents`, which drops the role in some browsers. */}
      <span role="status" className="flex shrink-0 items-start">
        {copied && <span className="sr-only">Copied, cleared from the clipboard in {seconds} seconds</span>}
        {error && <span className="shrink-0 text-[11px] text-danger">{error}</span>}
      </span>
      {shown && shown.problems.length > 0 && (
        <span className="shrink-0 text-[11px] text-danger" title={shown.problems.map((p) => `${p.key}: ${p.problem}`).join("\n")}>
          {shown.problems.length} unresolved
        </span>
      )}
    </span>
  );
}

/**
 * A TOTP key's current code (docs/secrets.md, "TOTP keys"): a click fetches it (audited as
 * `secrets.totp`) and shows it with a ring counting down its step. It hides when the step ends, and
 * again as a revealed value does (`useMaskAgain`). Reduced motion: the ring steps, it doesn't glide.
 */
export function TotpCode({ load }: { load: () => Promise<Totp> }) {
  const reduced = useReducedMotion();
  const [shown, setShown] = useState<Totp | null>(null);
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [now, setNow] = useState(() => Date.now());

  useMaskAgain(shown, () => setShown(null));
  useEffect(() => {
    if (!shown) return;
    setNow(Date.now());
    const tick = setInterval(() => setNow(Date.now()), 1000);
    const end = setTimeout(() => setShown(null), Math.max(0, shown.expires_at - Date.now()));
    return () => {
      clearInterval(tick);
      clearTimeout(end);
    };
  }, [shown]);

  const show = async () => {
    if (shown) return setShown(null);
    setBusy(true);
    setError(null);
    try {
      setShown(await load());
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const copy = async () => {
    if (!shown) return;
    try {
      await copySecret(shown.code);
    } catch {
      return setError("Your browser didn't let roll copy.");
    }
    setCopied(true);
    setTimeout(() => setCopied(false), 1200);
  };

  const left = shown ? Math.max(0, Math.ceil((shown.expires_at - now) / 1000)) : 0;
  const ring = 2 * Math.PI * 6;
  return (
    <span className="flex shrink-0 items-center gap-1">
      {shown ? (
        <>
          <button onClick={show} aria-label="Hide the code" title="Hide" className="min-h-6 rounded px-1 py-0.5 font-mono text-[12px] tracking-[0.08em] text-fg tabular-nums transition-colors hover:bg-fg/[0.04]">
            <span data-revealed>{shown.code}</span>
          </button>
          <svg viewBox="0 0 16 16" className="size-3.5 -rotate-90" role="img" aria-label={`${left} s left`}>
            <circle cx="8" cy="8" r="6" fill="none" strokeWidth="1.5" className="stroke-line-2" />
            <circle
              cx="8"
              cy="8"
              r="6"
              fill="none"
              strokeWidth="1.5"
              strokeLinecap="round"
              className={`stroke-accent ${reduced ? "" : "transition-[stroke-dashoffset] duration-1000 ease-linear"}`}
              strokeDasharray={ring}
              strokeDashoffset={ring * (1 - left / shown.period)}
            />
          </svg>
          <span className="w-6 font-mono text-[11px] text-subtle tabular-nums">{left}s</span>
          <button onClick={copy} className={iconButton} aria-label="Copy the code" title="Copy">
            {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
          </button>
        </>
      ) : (
        <button onClick={show} disabled={busy} className={`${ghost} h-6 px-1.5`} aria-label="Show the one-time code" title="The current one-time code (audited)">
          <Timer className="size-3.5" strokeWidth={1.5} />
          {busy ? <span className="shimmer">code…</span> : "code"}
        </button>
      )}
      {error && <span className="text-[11px] text-danger">{error}</span>}
    </span>
  );
}

/** A selectable chip (environments and actions in a token's scope). */
export function Chip({ on, onClick, children, title }: { on: boolean; onClick: () => void; children: ReactNode; title?: string }) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-pressed={on}
      title={title}
      className={`inline-flex h-6 items-center gap-1 rounded-md border px-2 text-[11.5px] transition-colors ${
        on ? "border-accent/50 bg-accent/[0.08] text-fg" : "border-line-2 text-muted hover:border-line-3 hover:text-fg"
      }`}
    >
      {children}
    </button>
  );
}

/** A section heading inside a view. */
export function Section({ title, aside, children, className = "" }: { title: ReactNode; aside?: ReactNode; children: ReactNode; className?: string }) {
  return (
    <section className={className}>
      <div className="mb-2 flex min-h-7 items-center gap-2">
        <h3 className="text-[13px] font-semibold tracking-[-0.015em]">{title}</h3>
        <span className="ml-auto flex items-center gap-1.5">{aside}</span>
      </div>
      {children}
    </section>
  );
}

/** A flat card for lists (`bg-panel`, hairline, the highlight). */
export const card = "rounded-xl border border-line-2 bg-panel inset-shadow-highlight";
