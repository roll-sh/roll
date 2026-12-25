import { useEffect, useState, useSyncExternalStore } from "react";
import { useKept } from "./agents/ui/kept";
import { ShellDialog as Dialog } from "./lazy-dialogs";
import { Link } from "./link";

/** Words, and what they name with where that is: going there answers no. A "\n" of its own begins a line. */
export type Said = string | { name: string; href: string };

/**
 * "Are you sure?" in roll's own dialog, never the browser's `confirm()` box (Linear's and Vercel's
 * way): `if (await confirmAction("Delete queue jobs? Its messages go with it.")) …`. The question
 * is the title and what follows it the lead; the button says the message's first word ("Delete",
 * "Purge", "Revoke"), in red when it removes something. Escape, a press outside and "Cancel"
 * answer no. `ConfirmHost` (in AppShell) draws it. `word`: what can't be undone asks for its name
 * typed first (GitHub's, Vercel's, Upstash's deletes), and the button waits for it. `code`: what
 * it's about in its own words ("where id < 9"), on one line under the question. In parts, what the
 * question names after its first part can be opened from it.
 *
 * Every question starts on its "no", red or not: whoever opened it with Enter has the key under their
 * finger still. One whose yes can be taken back, or that touches nothing live, may start on its yes by
 * saying why (`startsOnYes: "Undo puts it back"`). A red one can't.
 */
export function confirmAction(asked: string | readonly Said[], options: Options = {}): Promise<boolean> {
  const parts = typeof asked === "string" ? [asked] : asked;
  let message = parts.map((p) => (typeof p === "string" ? p : p.name)).join("");
  // Nothing draws it (a page outside the frame): the browser's own box, rather than no answer.
  if (hosts === 0 && options.code) message += "\n\n" + options.code;
  if (hosts === 0) return Promise.resolve(options.word ? window.prompt(`${message}\n\nType ${options.word} to confirm.`) === options.word : window.confirm(message));
  return new Promise((answer) => {
    pending?.answer(false);
    const q = message.indexOf("?");
    const title = q > 0 ? message.slice(0, q + 1) : message;
    const lead = q <= 0 ? "" : parts.length === 1 ? message.slice(q + 1).trim() : [message.slice(q + 1, String(parts[0]).length).trimStart(), ...parts.slice(1)];
    const verb = options.action ?? message.split(/[\s?]/)[0];
    const danger = options.danger ?? /^(delete|remove|purge|revoke|force-close|cancel|replace|issue|stop)/i.test(verb);
    // "Cancel this run?" can't offer Cancel twice.
    const keep = options.keep ?? (/^cancel$/i.test(verb) ? "Go back" : "Cancel");
    pending = { title, lead, action: verb, keep, danger, yes: !danger && !!options.startsOnYes, word: options.word, code: options.code, answer };
    emit();
  });
}

type Options = { action?: string; keep?: string; word?: string; code?: string } & ({ danger?: boolean; startsOnYes?: undefined } | { danger: false; startsOnYes: string });
type Pending = { title: string; lead: string | Said[]; action: string; keep: string; danger: boolean; /** Starts on its yes. */ yes: boolean; word?: string; code?: string; answer: (yes: boolean) => void };
let pending: Pending | null = null;
let hosts = 0;
const listeners = new Set<() => void>();
const emit = () => listeners.forEach((l) => l());
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};

function settle(yes: boolean) {
  const p = pending;
  pending = null;
  emit();
  p?.answer(yes);
}

function Lead({ said }: { said: readonly Said[] }) {
  const lines: Said[][] = [[]];
  for (const p of said) {
    if (p === "\n") lines.push([]);
    else if (p) lines.at(-1)!.push(p);
  }
  // The same thing can be named twice, so its place is its key.
  return lines
    .filter((l) => l.length)
    .map((line, n) => (
      <span key={n} className="block [&+&]:mt-1.5">
        {line.map((p, i) =>
          typeof p === "string" ? (
            p
          ) : (
            <Link key={i} href={p.href} className="text-accent hover:underline" onClick={(e) => !(e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) && settle(false)}>
              {p.name}
            </Link>
          ),
        )}
      </span>
    ));
}

export function ConfirmHost() {
  useEffect(() => {
    hosts++;
    return () => {
      hosts--;
    };
  }, []);
  const current = useSyncExternalStore(subscribe, () => pending, () => null);
  const kept = useKept(current);
  const shown = kept.value;
  const [typed, setTyped] = useState("");
  useEffect(() => setTyped(""), [current]);
  if (!shown) return null;
  const ready = !shown.word || typed === shown.word;
  const lead = typeof shown.lead === "string" ? shown.lead : <Lead said={shown.lead} />;
  return (
    <Dialog
      key={kept.key}
      open={kept.open}
      onClose={() => settle(false)}
      onExited={kept.onExited}
      title={shown.title}
      lead={
        shown.code ? (
          <>
            <code title={shown.code} className="mt-1.5 mb-2 block truncate font-mono text-[12px] text-fg">
              {shown.code}
            </code>
            {lead}
          </>
        ) : (
          lead || undefined
        )
      }
      // The longest name there is has no place to break.
      className="w-[min(440px,100%)] wrap-anywhere"
      // A form that floats can ask, and stays as it was behind the question.
      over
      footer={
        <>
          <button type="button" autoFocus={!shown.yes && !shown.word} onClick={() => settle(false)} className="h-8 shrink-0 rounded-md px-3 text-[12.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
            {shown.keep}
          </button>
          <button
            type="button"
            autoFocus={shown.yes && !shown.word}
            disabled={!ready}
            onClick={() => ready && settle(true)}
            className={`flex min-h-8 items-center rounded-md px-3 py-1 text-left text-[12.5px] font-medium transition-opacity hover:opacity-90 disabled:opacity-40 ${shown.danger ? "bg-danger-fill text-white" : "bg-fg text-bg"}`}
          >
            {shown.action}
          </button>
        </>
      }
    >
      {shown.word ? (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (ready) settle(true);
          }}
        >
          <label className="block space-y-1.5">
            <span className="block text-[12px] text-muted">
              Type <span className="font-mono text-fg">{shown.word}</span> to confirm
            </span>
            <input
              autoFocus
              value={typed}
              onChange={(e) => setTyped(e.target.value)}
              spellCheck={false}
              autoComplete="off"
              className="h-8 w-full rounded-md border border-line-2 bg-raised px-2 font-mono text-[12.5px] text-fg outline-none focus:border-accent/60"
            />
          </label>
        </form>
      ) : null}
    </Dialog>
  );
}
