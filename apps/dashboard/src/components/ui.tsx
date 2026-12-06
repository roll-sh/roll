import { DotField, HorizonMark } from "@roll/brand";
import { Check, Copy, Eye, EyeOff, RefreshCw } from "lucide-react";
import { useEffect, useState, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { ROLL_API } from "@/lib/roll-api";
import { ago as since } from "@/lib/time";
import { SkeletonLines, SkeletonList, SkeletonPage } from "./loading";
import { useMarkBusy } from "./mark-state";
import { copyPlain } from "@/lib/clipboard";

/** Shared building blocks of the dashboard pages (Postgres, Redis). */

export const btn =
  "inline-flex items-center gap-1.5 rounded-lg border border-line px-2.5 py-1.5 text-[12px] text-muted transition hover:border-line-2 hover:text-fg disabled:opacity-40";
export const primary =
  "inline-flex shrink-0 items-center gap-1.5 rounded-lg bg-fg px-3 py-1.5 text-[13px] font-medium text-bg transition hover:opacity-85 disabled:opacity-50";
export const danger =
  "inline-flex shrink-0 items-center gap-1.5 rounded-lg bg-danger-fill px-3 py-1.5 text-[13px] font-medium text-white transition hover:opacity-85 disabled:opacity-40";
export const input =
  "rounded-lg border border-line bg-panel px-2.5 py-1.5 text-[13px] outline-none transition placeholder:text-subtle focus:border-line-2";
export const panel = "min-w-0 rounded-xl border border-line bg-panel";

export function ago(ts: number) {
  return since(ts, Date.now() / 1000);
}

export function useCopy() {
  const [copied, setCopied] = useState<string | null>(null);
  // "Copied" only once it was: a roll served over plain http copies through a selection instead.
  const copy = (key: string, text: string) =>
    void copyPlain(text).then(() => {
      setCopied(key);
      setTimeout(() => setCopied((c) => (c === key ? null : c)), 1200);
    }, () => {});
  return { copied, copy };
}

/** A panel with the standard title row. */
export function Panel({
  title,
  aside,
  className = "",
  children,
}: {
  title: ReactNode;
  aside?: ReactNode;
  className?: string;
  children: ReactNode;
}) {
  return (
    <section className={`${panel} flex flex-col ${className}`}>
      <div className="flex min-h-14 items-center justify-between gap-3 border-b border-line px-5 py-3">
        <h2 className="text-[15px] font-medium">{title}</h2>
        {aside}
      </div>
      {children}
    </section>
  );
}

/** A secret-bearing value with reveal and copy. */
export function SecretField({
  id,
  value,
  masked,
  copied,
  onCopy,
}: {
  id: string;
  value: string;
  masked: string;
  copied: string | null;
  onCopy: (key: string, text: string) => void;
}) {
  const [reveal, setReveal] = useState(false);
  return (
    <div className="flex items-center gap-1 rounded-lg border border-line bg-bg px-2.5 py-2">
      {/* Cut to its row; the whole of what it shows on hover (masked until revealed). */}
      <code title={reveal ? value : masked} className="min-w-0 flex-1 truncate font-mono text-[11px]">
        {reveal ? value : masked}
      </code>
      {masked !== value && (
        <button
          onClick={() => setReveal((r) => !r)}
          className="p-1 text-subtle hover:text-fg"
          title={reveal ? "Hide" : "Reveal"}
          aria-label={reveal ? "Hide" : "Reveal"}
        >
          {reveal ? <EyeOff className="size-3.5" /> : <Eye className="size-3.5" />}
        </button>
      )}
      <CopyButton id={id} text={value} copied={copied} onCopy={onCopy} />
    </div>
  );
}

export function CopyButton({
  id,
  text,
  copied,
  onCopy,
}: {
  id: string;
  text: string;
  copied: string | null;
  onCopy: (key: string, text: string) => void;
}) {
  return (
    <button onClick={() => onCopy(id, text)} className="p-1 text-subtle hover:text-fg" title="Copy" aria-label="Copy">
      {copied === id ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
    </button>
  );
}

/**
 * A menu's or popover's dismissal: a press outside `root`, or Escape, closes it. Escape also gives
 * the keyboard back to `trigger` when it was inside: a closed panel is unmounted or inert, and focus
 * would fall to the page.
 */
export function useDismiss(open: boolean, close: () => void, root: RefObject<HTMLElement | null>, trigger?: RefObject<HTMLElement | null>) {
  useEffect(() => {
    if (!open) return;
    const away = (e: PointerEvent) => root.current && !root.current.contains(e.target as Node) && close();
    const esc = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape") return;
      const inside = !!root.current?.contains(document.activeElement);
      close();
      if (inside) trigger?.current?.focus();
    };
    document.addEventListener("pointerdown", away);
    document.addEventListener("keydown", esc);
    return () => {
      document.removeEventListener("pointerdown", away);
      document.removeEventListener("keydown", esc);
    };
  }, [open, close, root, trigger]);
}

/**
 * Enter in one of a container's text fields does what its primary button does, once `ready` (the
 * button's own condition): for forms whose fields have no `<form>` around them because the
 * container holds other buttons (pickers, tabs) that mustn't submit. A field that handles Enter
 * itself (`preventDefault`), checkboxes, radios and an IME's composition are left alone. Spread on
 * the container: `<div onKeyDown={enterSubmits(ready, submit)}>`.
 */
export function enterSubmits(ready: boolean, submit: () => void) {
  return (e: KeyboardEvent<HTMLElement>) => {
    const t = e.target;
    if (e.key !== "Enter" || e.defaultPrevented || e.nativeEvent.isComposing || !(t instanceof HTMLInputElement) || t.type === "checkbox" || t.type === "radio") return;
    if (!ready) return;
    e.preventDefault();
    submit();
  };
}

/**
 * Arrow keys walk the controls inside the element the handler is on (a menu with its trigger, a
 * command menu's search and options): down to the next, up to the previous, holding at the ends.
 * Anything in a closed (inert) panel is skipped.
 */
export function walkArrows(e: KeyboardEvent<HTMLElement>) {
  if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
  const stops = [...e.currentTarget.querySelectorAll<HTMLElement>("input, button:not(:disabled), a[href]")].filter((el) => !el.closest("[inert]"));
  const at = stops.indexOf(document.activeElement as HTMLElement);
  if (at < 0) return;
  e.preventDefault();
  stops[Math.min(stops.length - 1, Math.max(0, at + (e.key === "ArrowDown" ? 1 : -1)))]?.focus();
}

/**
 * A row or cell that opens, selects or expands on a click, by keyboard too: it takes Tab, and Enter
 * or Space on it (not on a button inside it) does what the click does. Spread it on the element in
 * place of `onClick`; `[data-press]` draws its focus ring inside it, so a scrolled table can't clip
 * the ring.
 */
export function pressable(onPress: () => void) {
  return {
    tabIndex: 0,
    "data-press": "",
    onClick: onPress,
    onKeyDown: (e: KeyboardEvent) => {
      if (e.target !== e.currentTarget || (e.key !== "Enter" && e.key !== " ")) return;
      e.preventDefault();
      onPress();
    },
  };
}

export function ErrorNote({ error }: { error: string | null }) {
  if (!error) return null;
  return (
    <p className="rise mt-4 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[13px] text-danger">{error}</p>
  );
}

/**
 * A read that failed, said as a failure with a Retry (never an empty list or a missing panel):
 * "Couldn't load deployments: <reason>". `className` places it (padding inside a panel).
 */
export function LoadError({ what, error, onRetry, className = "px-5 py-4" }: { what?: string; error: string; onRetry: () => void; className?: string }) {
  return (
    <div role="alert" className={`flex flex-wrap items-center justify-between gap-3 ${className}`}>
      <p className="min-w-0 break-words text-[13px] text-danger">
        {what && <>Couldn&apos;t load {what}: </>}
        {error}
      </p>
      <button type="button" onClick={onRetry} className={btn}>
        <RefreshCw className="size-3.5" strokeWidth={1.5} /> Retry
      </button>
    </div>
  );
}

/**
 * A page's content while its first answer is on the way: the shared skeleton (components/loading.tsx)
 * in the content's shape, faded in only if the wait passes 150 ms, with the marks thinking.
 * `shape`: `rows` a list panel (the default); `list` a product's figures and list (Redis, NoSQL,
 * search); `detail` one database's page; `lines` rows inside a panel or form that's already drawn.
 */
export function Connecting({
  rows = 3,
  shape = "rows",
  label = "Loading",
}: {
  rows?: number;
  shape?: "rows" | "list" | "detail" | "lines";
  /** What a screen reader hears ("Loading rules…"). */
  label?: string;
}) {
  useMarkBusy(true);
  return (
    <div aria-busy="true" className={`skeleton-in ${shape === "lines" ? "" : shape === "detail" ? "mt-2" : "mt-6"}`}>
      <span className="sr-only" role="status">
        {label}
      </span>
      {shape === "lines" ? <SkeletonLines rows={rows} /> : shape === "rows" ? <SkeletonList rows={rows} /> : <SkeletonPage shape={shape} />}
    </div>
  );
}

/** A quiet hero panel over the dot field, for empty and offline states. */
export function EmptyPanel({ children }: { children: ReactNode }) {
  return (
    <section className="arrive relative isolate mt-6 overflow-hidden rounded-xl border border-line bg-panel">
      <DotField spacing={18} radius={90} className="-z-10 text-fg" />
      <div className="flex flex-col items-start gap-3 p-8">{children}</div>
    </section>
  );
}

/**
 * roll's API isn't answering: one message on every page, said the way a person needs it, with Try
 * again. How to start rolld (and a product's own notes, `children`) shows only in a development
 * build: a person on roll.sh never sees `cargo run`.
 */
export function Offline({ what = "roll", api = ROLL_API, children }: { what?: string; api?: string; children?: ReactNode }) {
  return (
    <EmptyPanel>
      <HorizonMark state="sleep" size={40} />
      <h2 className="text-[15px] font-medium">Can&apos;t reach {what}</h2>
      <p className="max-w-md text-[13px] text-muted">
        roll&apos;s API at <code className="font-mono text-fg">{api.replace(/^https?:\/\//, "")}</code> isn&apos;t answering. Check your connection, then try again.
      </p>
      <button type="button" onClick={() => window.location.reload()} className={btn}>
        <RefreshCw className="size-3.5" strokeWidth={1.5} /> Try again
      </button>
      {import.meta.env.DEV && (
        <div className="space-y-2 border-t border-line pt-3 text-[12px] text-subtle">
          <p>Developing? Start rolld from the repo root (needs Docker):</p>
          <pre className="rounded-lg border border-line bg-bg px-3 py-2 font-mono text-[12px] text-fg">cargo run -p rolld</pre>
          {children}
        </div>
      )}
    </EmptyPanel>
  );
}

/** Stat tiles in a hairline grid. Numbers are Geist Mono. */
/** A figure that's a word ("scaled to zero", "active"), not a number or an id: set in the UI face. */
const isWord = (v: ReactNode) => typeof v === "string" && /\p{L}{3}/u.test(v) && !/\d/.test(v);
/** An address ("127.0.0.1:48211", "*.search.roll.sh"): smaller on a phone, so its port isn't broken onto a line of its own. */
const isAddress = (v: ReactNode) => typeof v === "string" && /[:/*]/.test(v) && v.length > 10;

export function Stats({
  items,
}: {
  items: { label: string; value: ReactNode; hint?: ReactNode; tone?: "ok" | "muted" }[];
}) {
  return (
    <div
      className={`grid grid-cols-2 gap-px overflow-hidden rounded-xl border border-line bg-line ${
        items.length >= 4 ? "lg:grid-cols-4" : "lg:grid-cols-3"
      }`}
    >
      {items.map((s) => (
        <div key={s.label} className="min-w-0 bg-panel p-4 sm:p-5">
          <p className="text-[12px] text-subtle">{s.label}</p>
          {/* On a phone two figures share a row: a word value ("scaled to zero") and the sub-line wrap
              rather than cut off. */}
          <p
            title={typeof s.value === "string" ? s.value : undefined}
            className={`mt-2 leading-tight font-semibold tracking-[-0.03em] break-words sm:truncate sm:text-xl ${isAddress(s.value) ? "text-[13px] break-all" : "text-lg"} ${isWord(s.value) ? "" : "font-mono tabular-nums"}`}
          >
            {s.value}
          </p>
          <div className={`mt-1 text-[12px] leading-snug sm:truncate ${s.tone === "ok" ? "text-ok" : "text-muted"}`}>{s.hint ?? " "}</div>
        </div>
      ))}
    </div>
  );
}

/**
 * The footer of a settings form, the same on every product: whether there are unsaved changes, then
 * Reset and Save on the right. `invalid`: there are changes, but one of them can't be saved yet.
 */
export function SaveBar({ dirty, busy, onReset, invalid = false, label = "Save" }: { dirty: boolean; busy: boolean; onReset: () => void; invalid?: boolean; label?: string }) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line pt-4">
      <span className="text-[12px] text-subtle">{dirty ? "Unsaved changes" : "Up to date"}</span>
      <div className="flex gap-2">
        {dirty && (
          <button type="button" onClick={onReset} className={btn}>
            Reset
          </button>
        )}
        <button type="submit" disabled={busy || !dirty || invalid} className={primary}>
          {busy ? <span className="shimmer">Saving…</span> : label}
        </button>
      </div>
    </div>
  );
}

/**
 * The dashboard's one on/off switch: the accent when on (an active state, AGENTS.md), the knob
 * sliding 150 ms, a focus ring for the keyboard. Put it inside a `<label>` with its text, or give it
 * an `aria-label`.
 */
export function Switch({ checked, onChange, disabled, "aria-label": ariaLabel }: { checked: boolean; onChange: (v: boolean) => void; disabled?: boolean; "aria-label"?: string }) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={`relative mt-0.5 inline-flex h-4 w-7 shrink-0 rounded-full border transition-colors duration-150 pointer-coarse:after:absolute pointer-coarse:after:-inset-x-1.5 pointer-coarse:after:-inset-y-2.5 pointer-coarse:after:content-[''] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent motion-reduce:transition-none ${
        checked ? "border-accent bg-accent" : "border-line-2 bg-panel-2"
      }`}
    >
      <span
        aria-hidden
        className={`absolute top-1/2 size-2.5 -translate-y-1/2 rounded-full transition-[left] duration-150 ease-out motion-reduce:transition-none ${checked ? "left-[14px] bg-white" : "left-[2px] bg-subtle"}`}
      />
    </button>
  );
}

/** A thin fill meter (memory used vs limit, …). */
export function Meter({ value, max, title }: { value: number; max: number; title?: string }) {
  const pct = max > 0 ? Math.min(100, (value / max) * 100) : 0;
  return (
    <div className="h-1 overflow-hidden rounded-full bg-line" title={title}>
      <div
        className={`h-full rounded-full transition-[width] duration-500 motion-reduce:transition-none ${
          pct >= 90 ? "bg-danger" : "bg-accent"
        }`}
        style={{ width: `${pct}%` }}
      />
    </div>
  );
}

/** Two-step destructive confirmation: type the name to enable the action. */
export function Confirm({
  word,
  action,
  busy,
  disabled = false,
  onConfirm,
  onCancel,
  children,
}: {
  word: string;
  action: string;
  busy: boolean;
  /** Holds the action back even once the word is typed (what it acts on isn't valid yet). */
  disabled?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
  children: ReactNode;
}) {
  const [typed, setTyped] = useState("");
  return (
    <form
      className="rise space-y-3 rounded-lg border border-danger/40 bg-danger/5 p-4"
      onSubmit={(e) => {
        e.preventDefault();
        if (typed === word && !disabled) onConfirm();
      }}
    >
      <div className="text-[13px] text-muted">{children}</div>
      <label className="block space-y-1">
        <span className="block text-[11px] text-subtle">
          Type <span className="font-mono text-fg">{word}</span> to confirm
        </span>
        <input
          autoFocus
          value={typed}
          onChange={(e) => setTyped(e.target.value)}
          className={`${input} w-full font-mono text-[12px]`}
          spellCheck={false}
        />
      </label>
      <div className="flex gap-2">
        <button type="submit" disabled={busy || disabled || typed !== word} className={danger}>
          {busy ? <span className="shimmer">Working…</span> : action}
        </button>
        <button type="button" onClick={onCancel} className={btn}>
          Cancel
        </button>
      </div>
    </form>
  );
}
