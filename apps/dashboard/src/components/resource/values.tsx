import { useCallback, useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Check, ChevronRight, Copy, Eye, EyeOff, Link2, X } from "lucide-react";
import { CLIPBOARD_MS, copySecret } from "@/lib/clipboard";
import { noticeFailed } from "@/lib/notice";
import type { ResourceKind } from "@/lib/workspace-api";
import { useWorkspace } from "@/lib/workspace-store";
import { useCovered } from "./covered";
import { Face } from "./face";
import { useCopies } from "./here";
import { useCopied } from "./top-row";
import { Exact } from "../workspace/exact";
import { unread } from "../workspace/trouble";
import "./values.css";
import "./values-list.css";

/*
 * Names with values, as a project's secrets and a service's variables: shown one at a time, typed
 * covered, copied without being shown. Nothing here asks a server. A pasted .env is read by pasted.ts.
 */

export { useCovered };

/** What's kept on the canvas and can give a secret its value. */
const placed: readonly string[] = ["postgres", "redis", "bucket", "queue", "stream", "search", "nosql", "tasks", "service", "sqlite", "mysql"] satisfies ResourceKind[];
/** What else can, by what it is. */
const others: Record<string, string> = {
  rotator: "Your own rotator",
  saas: "A vendor's key",
  aws: "AWS role",
  aws_iam_user: "AWS user",
  outside_database: "Outside database",
  directory: "Directory",
  snowflake: "Snowflake",
  mongodb_atlas: "MongoDB Atlas",
  pki: "Certificate",
  ssh: "SSH certificate",
  gcp: "Google Cloud",
  azure: "Azure",
  github_app: "GitHub App",
  kubernetes: "Kubernetes",
};
/** What a link's value comes from, by the name it has on the canvas. */
export function useNamed() {
  const { inventory } = useWorkspace();
  return useCallback((l: { kind: string; ref: string }) => inventory.get(`${l.kind}:${l.ref}`)?.name ?? others[l.kind] ?? l.ref, [inventory]);
}
export function Origin({ kind, size = 14 }: { kind: string; size?: number }) {
  return placed.includes(kind) ? <Face kind={kind as ResourceKind} size={size} /> : <Link2 width={size} height={size} />;
}

export function CopyText({ text, label = "Copy" }: { text: string; label?: string }) {
  const [copied, copy] = useCopied();
  return (
    <button type="button" className="sk-button sk-icon" title={label} aria-label={copied ? "Copied" : label} data-copied={copied || undefined} onClick={() => copy(text)}>
      {copied ? <Check /> : <Copy />}
    </button>
  );
}

type Shown = { at: string; value: string; problem?: string };
/** The one value a page shows. `<ShownValue>` draws nothing else, so nothing stays on screen past its time. */
export function useShown() {
  const [now, set] = useState<Shown | null>(null);
  const hide = useCallback(() => set(null), []);
  useCovered(now, hide);
  /** `at` is where on the page it belongs. */
  const show = useCallback((at: string, value: string, problem?: string) => set({ at, value, problem }), []);
  return { now, show, hide };
}
export type OneShown = ReturnType<typeof useShown>;

/** The value, when it's this place's turn. `says` is what's true of showing it, as that it was recorded. */
export function ShownValue({ of: { now }, at, says }: { of: OneShown; at: string; says?: ReactNode }) {
  if (now?.at !== at) return null;
  return (
    <div className="sk-shown">
      <code>{now.value || <i>Empty</i>}</code>
      <p>
        {now.problem ?? says}
        <i />
      </p>
    </div>
  );
}

const COPIED = `Copied. It leaves the clipboard in ${CLIPBOARD_MS / 1000} seconds`;
/** Copies a value without showing it. It's asked for by the click. */
export function CopyValue({ load, label }: { load: () => Promise<string>; label: string }) {
  const [copied, set] = useState(false);
  const copy = useCopies();
  useEffect(() => {
    if (!copied) return;
    const id = setTimeout(() => set(false), 2600);
    return () => clearTimeout(id);
  }, [copied]);
  return (
    <>
      <button type="button" className="sk-button sk-icon sk-copies" title="Copy" aria-label={copied ? "Copied" : label} data-copied={copied || undefined} onClick={() => void copy(load()).then(set, (e) => noticeFailed("Couldn't copy it", e))}>
        {copied ? <Check /> : <Copy />}
        {copied && (
          <span className="pop pop-in" aria-hidden>
            {COPIED}
          </span>
        )}
      </button>
      {copied && (
        <span className="sr-only" role="status">
          {COPIED}
        </span>
      )}
    </>
  );
}

/** The column beside the list, whatever it's about. */
export function Panel({ title, close, tools, children }: { title: ReactNode; close: () => void; tools?: ReactNode; children: ReactNode }) {
  return (
    <div className="sk-panel">
      <div className="sk-panel-head">
        <h2>{title}</h2>
        {tools}
        <button type="button" className="sk-button sk-icon" onClick={close} aria-label="Close" title="Close (Esc)">
          <X />
        </button>
      </div>
      {children}
    </div>
  );
}

/**
 * Where a value is typed: covered, as many lines as it has (a key file has thirty), Enter saves.
 * `bad` says under it why it can't be what's asked for. `plain` leaves it uncovered: only for a
 * reference to another value (`${{ api.URL }}`), never for a value somebody types.
 */
export function Typed({ value, set, label, placeholder, paste, auto, bad, enter, plain }: { value: string; set: (v: string) => void; label: string; placeholder?: string; paste?: (text: string) => boolean; auto?: boolean; bad?: string | null; enter?: () => void; plain?: boolean }) {
  const [seen, see] = useState(false);
  const why = useId();
  useCovered(seen, () => see(false));
  const field = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    if (!auto) return;
    field.current?.focus({ preventScroll: true });
    // Opened from further down, it comes into sight.
    field.current?.scrollIntoView({ block: "nearest" });
  }, [auto]);
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key !== "Enter" || e.shiftKey || e.nativeEvent.isComposing || !enter) return;
    e.preventDefault();
    enter();
  };
  return (
    <>
      <span className="sk-typed">
        <textarea
          ref={field}
          rows={1}
          value={value}
          aria-label={label}
          aria-invalid={!!bad || undefined}
          aria-describedby={bad ? why : undefined}
          placeholder={placeholder}
          data-hidden={(!plain && !seen && !!value) || undefined}
          spellCheck={false}
          autoComplete="off"
          autoCapitalize="off"
          data-1p-ignore
          onChange={(e) => set(e.target.value)}
          onPaste={(e) => {
            if (paste?.(e.clipboardData.getData("text"))) e.preventDefault();
          }}
          onKeyDown={onKeyDown}
        />
        {value && !plain && (
          <button type="button" className="sk-button sk-icon" onClick={() => see(!seen)} title={seen ? "Hide" : "Show"} aria-label={seen ? "Hide what's typed" : "Show what's typed"}>
            {seen ? <EyeOff /> : <Eye />}
          </button>
        )}
      </span>
      {bad && (
        <span className="sk-bad" id={why} role="status">
          {bad}
        </span>
      )}
    </>
  );
}

export function Chips({ label, of, on, set }: { label: string; of: readonly { slug: string; name: string }[]; on: readonly string[]; set: (v: string[]) => void }) {
  return (
    <div className="sk-chips" role="group" aria-label={label}>
      {of.map((e) => (
        <button type="button" key={e.slug} aria-pressed={on.includes(e.slug)} onClick={() => set(on.includes(e.slug) ? on.filter((x) => x !== e.slug) : of.filter((x) => on.includes(x.slug) || x.slug === e.slug).map((x) => x.slug))}>
          {e.name}
        </button>
      ))}
    </div>
  );
}

/** What's looked at now and then, under one line. */
export function Fold({ title, says, children }: { title: string; says?: ReactNode; children: ReactNode }) {
  const [open, set] = useState(false);
  return (
    <section className="sk-fold">
      <button type="button" aria-expanded={open} onClick={() => set(!open)}>
        {title}
        {!open && says && <small>{says}</small>}
        <ChevronRight />
      </button>
      {open && <div>{children}</div>}
    </section>
  );
}

/** One line of it: its name, and what it is or what changes it. */
/** One thing on the page couldn't be read, and the rest of it could. */
export function Unread({ what, error, again, className = "sk-note" }: { what: string; error: Error; again: () => Promise<void>; className?: string }) {
  const { says, exact } = unread(error);
  return (
    <div className={"sk-unread " + className} role="alert">
      <div>
        Couldn&apos;t read {what}. {says}
        <Exact key={exact} text={exact} />
      </div>
      <button type="button" className="sk-button sk-outline" onClick={() => void again()}>
        Try again
      </button>
    </div>
  );
}

export function Fact({ name, children }: { name: string; children: ReactNode }) {
  return (
    <div className="sk-fact">
      <span>{name}</span>
      {children}
    </div>
  );
}
