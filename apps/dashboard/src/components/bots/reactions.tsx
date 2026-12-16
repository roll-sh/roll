import { SmilePlus } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { codeApi, type Reaction, type ReactionEmoji } from "@/lib/code-api";
import { useDismiss } from "../menu-keys";

/** GitHub's eight, in its picker's order, with the character each shows as. */
export const EMOJI: [ReactionEmoji, string, string][] = [
  ["+1", "👍", "Thumbs up"],
  ["-1", "👎", "Thumbs down"],
  ["laugh", "😄", "Laugh"],
  ["hooray", "🎉", "Hooray"],
  ["confused", "😕", "Confused"],
  ["heart", "❤️", "Heart"],
  ["rocket", "🚀", "Rocket"],
  ["eyes", "👀", "Eyes"],
];
const glyph = (e: ReactionEmoji) => EMOJI.find(([k]) => k === e)?.[1] ?? e;
const word = (e: ReactionEmoji) => EMOJI.find(([k]) => k === e)?.[2] ?? e;

export interface Reactions {
  of: (comment?: string) => Reaction[];
  toggle: (emoji: ReactionEmoji, comment?: string) => void;
  /** Whether the viewer can react (signed in). */
  can: boolean;
}

/** One read of a page's reactions (its subject's and its comments'), and a toggle that shows at once
 *  and reads them again if the server says otherwise. */
export function useReactions(kind: "change" | "work", id: string, can: boolean): Reactions {
  const [all, setAll] = useState<{ subject: Reaction[]; comments: Record<string, Reaction[]> }>({ subject: [], comments: {} });
  // No subject yet (its page is still reading it): nothing to read.
  const read = useCallback(() => (id ? codeApi.reactions(kind, id).then(setAll, () => {}) : Promise.resolve()), [kind, id]);
  useEffect(() => void read(), [read]);
  const toggle = (emoji: ReactionEmoji, comment?: string) => {
    const list = comment ? (all.comments[comment] ?? []) : all.subject;
    const had = list.find((r) => r.emoji === emoji);
    const on = !had?.mine;
    const next: Reaction[] = had
      ? list.map((r) => (r.emoji === emoji ? { ...r, mine: on, count: r.count + (on ? 1 : -1) } : r)).filter((r) => r.count > 0)
      : [...list, { emoji, count: 1, mine: true, people: [] }];
    setAll((a) => (comment ? { ...a, comments: { ...a.comments, [comment]: next } } : { ...a, subject: next }));
    codeApi.react(kind, id, emoji, on, comment).then(() => void read(), () => void read());
  };
  return { of: (comment) => (comment ? (all.comments[comment] ?? []) : all.subject), toggle, can };
}

/** A thing's reactions as chips (pressed when one is yours, its people on hover), and a picker. */
export function ReactionBar({ reactions, comment }: { reactions: Reactions; comment?: string }) {
  const list = reactions.of(comment);
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLSpanElement>(null);
  useDismiss(open, () => setOpen(false), root);
  if (!list.length && !reactions.can) return null;
  const chip = "inline-flex h-6 items-center gap-1 rounded-full border px-2 text-[12px] tabular-nums transition-colors disabled:cursor-default";
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      {list.map((r) => (
        <button
          key={r.emoji}
          type="button"
          aria-pressed={r.mine}
          disabled={!reactions.can}
          onClick={() => reactions.toggle(r.emoji, comment)}
          title={r.people.length ? `${r.people.join(", ")}${r.count > r.people.length ? ` and ${r.count - r.people.length} more` : ""} reacted with ${word(r.emoji)}` : word(r.emoji)}
          aria-label={`${word(r.emoji)}: ${r.count}${r.mine ? ", yours" : ""}`}
          className={`${chip} ${r.mine ? "border-accent/50 bg-accent/10 text-fg" : "border-line-2 text-muted hover:border-line-3 hover:text-fg"}`}
        >
          <span aria-hidden>{glyph(r.emoji)}</span>
          {r.count}
        </button>
      ))}
      {reactions.can && (
        <span ref={root} className="relative">
          <button type="button" aria-label="Add a reaction" aria-expanded={open} onClick={() => setOpen((o) => !o)} className={`${chip} border-line-2 text-subtle hover:border-line-3 hover:text-fg`}>
            <SmilePlus className="size-3.5" strokeWidth={1.5} />
          </button>
          {open && (
            <span role="menu" className="pop pop-in absolute top-[calc(100%+6px)] left-0 z-30 flex origin-top-left gap-0.5 rounded-xl p-1 motion-reduce:animate-none">
              {EMOJI.map(([e, g, w]) => (
                <button
                  key={e}
                  type="button"
                  role="menuitem"
                  aria-label={w}
                  title={w}
                  onClick={() => (reactions.toggle(e, comment), setOpen(false))}
                  className={`grid size-8 place-items-center rounded-lg text-[16px] transition-colors hover:bg-fg/[0.06] ${list.some((r) => r.emoji === e && r.mine) ? "bg-accent/10" : ""}`}
                >
                  {g}
                </button>
              ))}
            </span>
          )}
        </span>
      )}
    </div>
  );
}
