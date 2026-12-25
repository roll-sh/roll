import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { flushSync } from "react-dom";
import { Plus } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { AddButton } from "../../settings";
import { backTo } from "../back-to";
import { why } from "../data";

/** What a setting is, for somebody who can't change it. */
export const Is = ({ children }: { children: ReactNode }) => <span className="bs-is">{children}</span>;

/** Escape closes what's typed into, and nothing under it. */
const leaves = (close: () => void) => (e: KeyboardEvent) => {
  if (e.key !== "Escape" || e.defaultPrevented) return;
  e.preventDefault();
  e.stopPropagation();
  backTo(e.currentTarget, close);
};

/** The answers to a question asked in place. The safe one has the focus and Escape gives it; the focus goes back to what asked. */
export function Sure({ no, keep, yes, go }: { no: () => void; keep: string; yes: string; go: () => void }) {
  const close = (from: Element) => {
    const place = from.closest(".ls-line, .bs-close");
    flushSync(no);
    place?.querySelector<HTMLElement>(".ls-remove, .ls-button")?.focus({ preventScroll: true });
  };
  return (
    <span
      className="bs-sure"
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close(e.currentTarget);
      }}
    >
      <button type="button" autoFocus className="ls-button" data-quiet onClick={(e) => close(e.currentTarget)}>
        {keep}
      </button>
      <button type="button" className="ls-button" data-danger onClick={(e) => (close(e.currentTarget), go())}>
        {yes}
      </button>
    </span>
  );
}

type Typed = { hint: string; check: (v: string) => string | undefined; add: (v: string) => void };
function TypeIt({ hint, check, add, close }: Typed & { close: () => void }) {
  const [wrong, say] = useState<string>();
  const id = useId();
  return (
    <form
      className="ls-typing"
      onKeyDown={leaves(close)}
      onSubmit={(e) => {
        e.preventDefault();
        const v = (new FormData(e.currentTarget).get("v") as string).trim();
        const no = v ? check(v) : undefined;
        if (no) return say(no);
        if (v) add(v);
        backTo(e.currentTarget, close);
      }}
    >
      <input name="v" autoFocus placeholder={hint} aria-label={hint} aria-invalid={!!wrong} aria-describedby={wrong && id} autoComplete="off" spellCheck={false} onChange={() => say(undefined)} />
      <button className="ls-button">Add</button>
      <button className="ls-button" data-quiet type="button" onClick={(e) => backTo(e.currentTarget, close)}>
        Cancel
      </button>
      {wrong && <p id={id}>{wrong}</p>}
    </form>
  );
}
/** Adds one of these with a press, or another one that's typed. */
export function Adder({ children, of, other, ...typed }: Typed & { children: ReactNode; of: readonly (readonly [string, ReactNode])[]; /** "Another folder…" */ other: string }) {
  const [typing, type] = useState(false);
  if (typing) return <TypeIt {...typed} close={() => type(false)} />;
  if (!of.length) return <AddButton onClick={() => type(true)}>{children}</AddButton>;
  return (
    <Menu>
      <MenuTrigger className="ls-add">
        <Plus />
        {children}
      </MenuTrigger>
      <MenuPopup align="start">
        {of.map(([v, text]) => (
          <MenuItem key={v} onClick={() => typed.add(v)}>
            {text}
          </MenuItem>
        ))}
        <MenuItem onClick={() => type(true)}>{other}</MenuItem>
      </MenuPopup>
    </Menu>
  );
}

/** Several things that are saved together. What's wrong is said under them, and what was typed stays. */
export function Form({ does, save, close, children }: { does: string; /** Throws what's wrong. `false`: they thought again. */ save: () => Promise<unknown>; close: () => void; children: ReactNode }) {
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const form = useRef<HTMLFormElement>(null);
  // What's opened has the focus, so Escape closes it and not the page under it.
  useEffect(() => {
    if (!form.current?.contains(document.activeElement)) form.current?.querySelector<HTMLElement>("input, button")?.focus();
  }, []);
  return (
    <form
      ref={form}
      className="bs-form"
      onKeyDown={leaves(() => busy || close())}
      onChange={() => say("")}
      onSubmit={async (e) => {
        e.preventDefault();
        const at = e.currentTarget;
        if (busy) return;
        work(true);
        say("");
        try {
          if ((await save()) !== false) return backTo(at, close);
          work(false);
        } catch (e) {
          say(why(e));
          work(false);
        }
      }}
    >
      {children}
      {wrong && <p role="alert">{wrong}</p>}
      <footer>
        <button className="ls-button" disabled={busy}>
          {busy ? "One moment…" : does}
        </button>
        <button type="button" className="ls-button" data-quiet disabled={busy} onClick={(e) => backTo(e.currentTarget, close)}>
          Cancel
        </button>
      </footer>
    </form>
  );
}
/** One thing in a `Form`, with its name before it. */
export function Row({ name, children }: { name: string; children: ReactNode }) {
  return (
    <div className="bs-row" role="group" aria-label={name}>
      <span>{name}</span>
      <div>{children}</div>
    </div>
  );
}
export function Field({ value, set, hint, name, unit, first }: { value: string; set: (v: string) => void; hint?: string; name: string; /** After it, as "days". */ unit?: string; first?: boolean }) {
  return (
    <label className="bs-field" data-short={unit ? true : undefined}>
      <input autoFocus={first} value={value} placeholder={hint} aria-label={name} inputMode={unit ? "numeric" : undefined} autoComplete="off" spellCheck={false} onChange={(e) => set(e.target.value)} />
      {unit && <span>{unit}</span>}
    </label>
  );
}
/** Any of these, each on or off. */
export function Several({ of, on, set }: { of: readonly (readonly [string, string])[]; on: readonly string[]; set: (on: string[]) => void }) {
  return (
    <>
      {of.map(([v, text]) => (
        <button key={v} type="button" className="bs-chip" aria-pressed={on.includes(v)} onClick={() => set(on.includes(v) ? on.filter((o) => o !== v) : [...on, v])}>
          {text}
        </button>
      ))}
    </>
  );
}

/** A folder as the bucket has it, or what's wrong with the one typed. Empty is all of it. */
export const folderOf = (typed: string) => {
  const f = typed.trim().replace(/^\/+/, "");
  return !f || f.endsWith("/") ? f : f + "/";
};
/** What a rule is for: a folder, or with a `*` at the end every name that starts so. */
export const startOf = (typed: string) => (typed.trim().endsWith("*") ? typed.trim().replace(/^\/+|\*+$/g, "") : folderOf(typed));
/** The same as it's typed and said. */
export const startSaid = (prefix: string) => (prefix && !prefix.endsWith("/") ? prefix + "*" : prefix);
export const ANY_START = "All, a folder, or logs-*";
/** Whole days, or nothing. */
export function daysOf(typed: string): number | null {
  if (!typed.trim()) return null;
  const n = Number(typed);
  if (!Number.isInteger(n) || n < 1) throw new Error("Days are a whole number, 1 or more");
  return n;
}
