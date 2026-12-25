import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { useKept } from "@/components/agents/ui/kept";
import { ShellDialog as Dialog } from "@/components/lazy-dialogs";
import type { Environment } from "@/lib/secrets-api";
import { Chips } from "../values";

type Asked = {
  /** "Delete DATABASE_URL?" */
  title: string;
  /** Where it could happen. */
  envs: readonly Environment[];
  /** The one that's open: only that is chosen to begin with. */
  open?: string | null;
  /** What goes and what stops, in those that are chosen. */
  says: (envs: readonly Environment[]) => string;
  action: string;
  danger?: boolean;
  /** What to type where it's one thing in one protected environment. With more, it's that environment's name. */
  name?: string;
};
type Waiting = Asked & { answer: (envs: string[] | undefined) => void };
let waiting: Waiting | null = null;
const heard = new Set<() => void>();
const now = () => waiting;
const hear = (f: () => void) => (heard.add(f), () => void heard.delete(f));
const set = (w: Waiting | null) => ((waiting = w), heard.forEach((f) => f()));

/** The word a protected environment asks for: whoever reads it knows which one it is. */
export const wordFor = (envs: readonly Pick<Environment, "name" | "protected">[], name?: string) => {
  const shut = envs.filter((e) => e.protected);
  return shut.length ? (envs.length === 1 && name ? name : shut.at(-1)!.name) : undefined;
};

/** Asks once for several environments: which ones, what goes there, and a name to type where one of them is protected. Nothing is chosen that isn't open. */
export const askWhere = (asked: Asked) => new Promise<string[] | undefined>((answer) => (waiting?.answer(undefined), set({ ...asked, answer })));
const settle = (envs?: string[]) => {
  const w = waiting;
  set(null);
  w?.answer(envs);
};

/** Draws it: once on the page. */
export function WhereAsked() {
  const kept = useKept(useSyncExternalStore(hear, now, () => null));
  // Whoever leaves the page said nothing.
  useEffect(() => () => settle(), []);
  return kept.value ? <Question key={kept.key} asked={kept.value} open={kept.open} gone={kept.onExited} /> : null;
}

function Question({ asked: { title, envs, open: first, says, action, danger, name }, open, gone }: { asked: Asked; open: boolean; gone: () => void }) {
  const [on, turn] = useState<readonly string[]>(() => envs.filter((e) => e.slug === first || envs.length === 1).map((e) => e.slug));
  const [typed, type] = useState("");
  const chosen = envs.filter((e) => on.includes(e.slug));
  const word = wordFor(chosen, name);
  const alone = useRef(envs.length === 1 && !!word).current;
  const ready = chosen.length > 0 && (!word || typed === word);
  return (
    <Dialog
      open={open}
      onClose={() => settle()}
      onExited={gone}
      title={title}
      className="w-[min(440px,100%)]"
      over
      footer={
        <>
          <button type="button" autoFocus={!alone} onClick={() => settle()} className="h-8 rounded-md px-3 text-[12.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
            Cancel
          </button>
          <button form="sk-question" disabled={!ready} className={`flex h-8 items-center rounded-md px-3 text-[12.5px] font-medium transition-opacity hover:opacity-90 disabled:opacity-40 ${danger ? "bg-danger-fill text-white" : "bg-fg text-bg"}`}>
            {action}
          </button>
        </>
      }
    >
      <form
        id="sk-question"
        className="sk-question"
        onSubmit={(e) => {
          e.preventDefault();
          if (ready) settle(chosen.map((e) => e.slug));
        }}
      >
        {envs.length > 1 && (
          <div>
            <Chips label="Where" of={envs} on={on} set={turn} />
            {envs.length > 2 && on.length < envs.length && (
              <button type="button" className="sk-link" onClick={() => turn(envs.map((e) => e.slug))}>
                Everywhere
              </button>
            )}
          </div>
        )}
        <p aria-live="polite">{chosen.length ? says(chosen) : "Choose where."}</p>
        {word && (
          <label>
            <span>
              Type <code>{word}</code> to confirm
            </span>
            <input autoFocus={alone} value={typed} onChange={(e) => type(e.target.value)} spellCheck={false} autoComplete="off" />
          </label>
        )}
      </form>
    </Dialog>
  );
}
