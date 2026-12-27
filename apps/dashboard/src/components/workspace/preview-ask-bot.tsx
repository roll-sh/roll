import { useCallback, useRef, useState } from "react";
import { BotChip } from "../bots/bot-chip";
import { LiveBotAvatar } from "../bots/live-avatar";
import { Connecting } from "../loading";
import { useDismiss } from "../menu-keys";
import { previewsApi, type Askable, type BotAsked } from "@/lib/previews-api";
import { errorText } from "./previews-common";

const TRIGGER = "h-6 shrink-0 rounded-md border border-line-2 px-2 text-[13px] whitespace-nowrap text-fg hover:bg-fg/[0.05] disabled:opacity-40";

/** What roll adds to the person's words, said before they ask. */
function carries(note: string | undefined, outside: boolean): string {
  if (!note) return "Your comment on the change: your words, that the preview failed and links to it. The error isn't in it, because everybody who can read the repository reads the comment.";
  if (outside) return "Your comment on the change: only your words. A note from outside the team is never quoted to a bot.";
  return "Your comment on the change: your words, the note, and links to its crop, replay and logs.";
}

/**
 * Ask a bot (docs/previews.md, "Ask a bot"): on a note, or on a failed preview's error (no
 * `note`), the viewer picks one of the bots their mention summons on the preview's change (roll
 * code's own list, `GET …/{id}/ask`) and says what they want. roll posts it as their comment on
 * the change, where the bot answers. `outside`: the note is from outside the team, so it's never
 * quoted and the viewer's own words are needed.
 */
export function AskBot({ previewId, note, outside = false, onAsked }: { previewId: string; note?: string; outside?: boolean; onAsked?: (asked: BotAsked) => void }) {
  const [open, setOpen] = useState(false);
  const [list, setList] = useState<Askable | null>(null);
  const [picked, setPicked] = useState<string | null>(null);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [asked, setAsked] = useState<BotAsked | null>(null);
  // One key an opening: a second press of Ask posts nothing new.
  const key = useRef("");
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const close = useCallback(() => setOpen(false), []);
  useDismiss(open, close, root, trigger);
  const toggle = () => {
    if (!open) {
      key.current = crypto.randomUUID();
      setError(null);
      previewsApi.askable(previewId).then(
        (l) => {
          setList(l);
          setPicked((p) => (l.bots.some((b) => b.name === p) ? p : (l.bots[0]?.name ?? null)));
        },
        (e) => setError(errorText(e)),
      );
    }
    setOpen(!open);
  };
  const send = async () => {
    if (!picked) return;
    setBusy(true);
    setError(null);
    try {
      const done = await previewsApi.askBot(previewId, { bot: picked, note, text: text.trim() || undefined, key: key.current });
      setAsked(done);
      setText("");
      setOpen(false);
      onAsked?.(done);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div ref={root} className="relative">
      <button ref={trigger} type="button" aria-haspopup="dialog" aria-expanded={open} onClick={toggle} className={TRIGGER}>
        {asked ? `Asked @${asked.bot}` : "Ask a bot"}
      </button>
      {open && (
        <div role="dialog" aria-label="Ask a bot" className="pop pop-in absolute top-[calc(100%+6px)] right-0 z-30 w-80 max-w-[calc(100vw-32px)] origin-top-right rounded-xl p-1.5 text-left motion-reduce:animate-none">
          {list === null && !error && (
            <div className="px-2 py-1.5">
              <Connecting shape="lines" rows={2} label="Reading who you can ask…" />
            </div>
          )}
          {list?.why && <p className="px-2 py-1.5 text-[13px] text-muted">Nobody to ask here: {list.why}.</p>}
          {list && !list.why && list.bots.length === 0 && <p className="px-2 py-1.5 text-[13px] text-muted">No bot you can ask on this change.</p>}
          {list && list.bots.length > 0 && (
            <>
              <ul role="listbox" aria-label="Which bot" className="max-h-56 overflow-y-auto">
                {list.bots.map((b) => (
                  <li key={b.name} role="option" aria-selected={b.name === picked}>
                    <button
                      type="button"
                      onClick={() => setPicked(b.name)}
                      className={`flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors duration-100 ${b.name === picked ? "bg-fg/[0.06]" : "hover:bg-fg/[0.06]"}`}
                    >
                      <LiveBotAvatar owner={b.owner} handle={b.name.split("/").pop()!} avatar={b.avatar} size={20} />
                      <span className="min-w-0 flex-1">
                        <span className="flex min-w-0 items-center gap-1.5">
                          <span className="truncate text-[13px] text-fg">{b.display_name || b.name}</span>
                          <span className="truncate font-mono text-[13px] text-muted">@{b.name}</span>
                          <BotChip />
                        </span>
                        {(b.hold || b.role) && <span className="block truncate text-[13px] text-subtle">{b.hold ? `on hold: ${b.hold}` : b.role}</span>}
                      </span>
                      {!b.hold && <span className="shrink-0 font-mono text-[12.5px] text-subtle tabular-nums">{b.busy ? `${b.busy} running` : "free"}</span>}
                    </button>
                  </li>
                ))}
              </ul>
              <textarea
                aria-label="What you're asking"
                value={text}
                onChange={(e) => setText(e.target.value)}
                maxLength={2000}
                rows={2}
                placeholder={outside ? "Say what you're asking…" : "What should it do? (optional)"}
                className="mt-1.5 w-full rounded-md border border-line-2 bg-canvas px-2 py-1.5 text-[13px] outline-none transition-colors placeholder:text-subtle focus:border-accent/60"
              />
              <div className="mt-1 flex items-start gap-2 px-0.5 pb-0.5">
                <p className="min-w-0 flex-1 text-[12.5px] leading-snug text-subtle">{carries(note, outside)}</p>
                <button type="button" disabled={busy || !picked || (outside && !text.trim())} onClick={() => void send()} className="h-6 shrink-0 rounded-md bg-fg px-2.5 text-[13px] font-medium text-canvas disabled:opacity-60">
                  {busy ? "Asking…" : "Ask"}
                </button>
              </div>
            </>
          )}
          {error && <p className="px-2 py-1 text-[13px] break-words text-danger">{error}</p>}
        </div>
      )}
    </div>
  );
}
