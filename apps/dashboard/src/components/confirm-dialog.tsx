import { useEffect, useState, useSyncExternalStore } from "react";
import { useKept } from "./agents/ui/kept";
import { ShellDialog as Dialog } from "./lazy-dialogs";

/**
 * "Are you sure?" in roll's own dialog, never the browser's `confirm()` box (Linear's and Vercel's
 * way): `if (await confirmAction("Delete queue jobs? Its messages go with it.")) …`. The question
 * is the title and what follows it the lead; the button says the message's first word ("Delete",
 * "Purge", "Revoke"), in red when it removes something. Escape, a press outside and "Cancel"
 * answer no. `ConfirmHost` (in AppShell) draws it. `word`: what can't be undone asks for its name
 * typed first (GitHub's, Vercel's, Upstash's deletes), and the button waits for it.
 */
export function confirmAction(message: string, options: { action?: string; keep?: string; danger?: boolean; word?: string } = {}): Promise<boolean> {
  // Nothing draws it (a page outside the frame): the browser's own box, rather than no answer.
  if (hosts === 0) return Promise.resolve(options.word ? window.prompt(`${message}\n\nType ${options.word} to confirm.`) === options.word : window.confirm(message));
  return new Promise((answer) => {
    pending?.answer(false);
    const q = message.indexOf("?");
    const title = q > 0 ? message.slice(0, q + 1) : message;
    const lead = q > 0 ? message.slice(q + 1).trim() : "";
    const verb = options.action ?? message.split(/[\s?]/)[0];
    const danger = options.danger ?? /^(delete|remove|purge|revoke|force-close|cancel|replace|issue|stop)/i.test(verb);
    // "Cancel this run?" can't offer Cancel twice.
    const keep = options.keep ?? (/^cancel$/i.test(verb) ? "Go back" : "Cancel");
    pending = { title, lead, action: verb, keep, danger, word: options.word, answer };
    emit();
  });
}

type Pending = { title: string; lead: string; action: string; keep: string; danger: boolean; word?: string; answer: (yes: boolean) => void };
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
  return (
    <Dialog
      key={kept.key}
      open={kept.open}
      onClose={() => settle(false)}
      onExited={kept.onExited}
      title={shown.title}
      lead={shown.lead || undefined}
      className="w-[min(440px,100%)]"
      footer={
        <>
          {/* Focus starts on the safe answer when the action removes something: Enter can't delete. */}
          <button type="button" autoFocus={shown.danger && !shown.word} onClick={() => settle(false)} className="h-8 rounded-md px-3 text-[12.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
            {shown.keep}
          </button>
          <button
            type="button"
            autoFocus={!shown.danger}
            disabled={!ready}
            onClick={() => ready && settle(true)}
            className={`flex h-8 items-center rounded-md px-3 text-[12.5px] font-medium transition-opacity hover:opacity-90 disabled:opacity-40 ${shown.danger ? "bg-danger-fill text-white" : "bg-fg text-bg"}`}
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
