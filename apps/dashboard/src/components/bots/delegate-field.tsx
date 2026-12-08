import { Plus, X } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { useDismiss } from "@/components/menu-keys";
import { botHref, viewerBots, type MentionOption, type SessionSummary, type WorkPerson } from "@/lib/bots-api";
import { LiveBotAvatar } from "./live-avatar";
import { BotChip } from "./bot-chip";
import { StateGlyph } from "./state-glyph";

/**
 * An issue's Assignee and, hanging under it on a connector, its Delegate (docs/code/bots.md §5.3,
 * Linear's pattern): a person answers for the issue, a bot does it. Writers pick the delegate from
 * the bots they can summon here (a `pop` list, ↑ ↓ and Enter) and can take it off again, which
 * stops its session. Everyone else reads who it is and what it's doing.
 */
export function DelegateField({
  work,
  repo,
  assignee,
  delegate,
  sessions,
  writer,
  onChanged,
}: {
  work: string;
  repo: string;
  assignee: WorkPerson | null;
  delegate: WorkPerson | null;
  /** The issue's bot sessions: who the delegate is and what it's doing. */
  sessions: readonly SessionSummary[];
  writer: boolean;
  onChanged: () => void;
}) {
  // What the writer just picked shows at once, and stays until the issue and its sessions say so.
  const [picked, setPicked] = useState<{ bot: Pick<Picked, "id" | "owner" | "handle"> | null } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const delegateId = delegate?.id ?? null;
  const fromSession = delegateId ? sessions.find((s) => s.bot === delegateId && s.open) ?? sessions.find((s) => s.bot === delegateId) : undefined;
  const known = delegateId && fromSession ? { id: delegateId, owner: fromSession.owner, handle: fromSession.handle } : null;
  useEffect(() => {
    if (picked && !busy && (picked.bot ? picked.bot.id === delegateId && known : delegateId === null)) setPicked(null);
  }, [picked, busy, delegateId, known]);
  const current = picked ? picked.bot : known;
  // Just handed over, before its session is read: it's starting.
  const state = current && fromSession && fromSession.bot === current.id ? fromSession.display : current ? "thinking" : null;

  const set = async (bot: Pick<Picked, "id" | "owner" | "handle"> | null) => {
    setBusy(true);
    setError(null);
    setPicked({ bot });
    try {
      await viewerBots.delegate(work, bot?.id ?? null);
      onChanged();
    } catch (e) {
      setPicked(null);
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="relative text-[13px]">
      <h2 className="text-[13px] font-semibold">Assignee</h2>
      <div className="mt-2 flex min-w-0 items-center gap-2">
        {assignee ? (
          <>
            <Portrait name={assignee.name} size={20} />
            <Link href={`/${encodeURIComponent(assignee.name)}`} className="truncate text-fg/90 hover:underline">
              {assignee.name}
            </Link>
          </>
        ) : (
          <span className="text-subtle">No one</span>
        )}
      </div>
      <div className="relative mt-1 ml-[9px] pl-[17px]">
        {/* The connector: from under the assignee down and across to the delegate. */}
        <span aria-hidden className="absolute top-0 left-0 h-[15px] w-[12px] rounded-bl-[6px] border-b border-l border-line-2" />
        <p className="sr-only">Delegate</p>
        <div className="flex min-h-[30px] min-w-0 items-center gap-2 pt-1">
          {current ? (
            <>
              <LiveBotAvatar owner={current.owner} handle={current.handle} size={20} state={state ?? undefined} />
              <Link href={botHref(current.owner, current.handle)} className="truncate font-medium text-fg/90 hover:underline">
                @{current.handle}
              </Link>
              <BotChip />
              {state && <StateGlyph state={state} word={false} />}
              {writer && (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => set(null)}
                  aria-label={`Take @${current.handle} off this issue`}
                  title="Take it off (stops its session; what it pushed stays)"
                  className="ml-auto grid size-6 max-sm:size-9 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40"
                >
                  <X className="size-3.5" />
                </button>
              )}
            </>
          ) : delegate && !picked ? (
            // A delegate whose session this reader can't see: its name is all there is.
            <span className="truncate font-medium text-fg/80">@{delegate.name}</span>
          ) : writer ? (
            <Picker repo={repo} onPick={set} disabled={busy} />
          ) : (
            <span className="text-subtle">No bot</span>
          )}
        </div>
      </div>
      {error && <p className="mt-1.5 text-[12px] text-danger">{error}</p>}
    </div>
  );
}

type Picked = { id: string; owner: string; handle: string };

function Picker({ repo, onPick, disabled }: { repo: string; onPick: (b: Picked) => void; disabled: boolean }) {
  const [open, setOpen] = useState(false);
  const [bots, setBots] = useState<MentionOption[] | null | undefined>(undefined);
  const [active, setActive] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useDismiss(open, () => setOpen(false), root, trigger);
  // Under its button, moved left only as far as it must to stay 16px inside the screen.
  const [shift, setShift] = useState(0);
  useLayoutEffect(() => {
    if (!open || !root.current || !trigger.current) return;
    const at = (trigger.current.parentElement ?? trigger.current).getBoundingClientRect().left;
    setShift(Math.min(0, window.innerWidth - 16 - (at + root.current.offsetWidth)));
  }, [open]);
  useEffect(() => {
    if (!open || bots !== undefined) return;
    viewerBots.mentionable(repo, "").then(
      (got) => setBots(got?.filter((o) => o.kind === "bot" && o.id) ?? null),
      () => setBots(null),
    );
  }, [open, bots, repo]);
  const list = bots ?? [];
  const choose = (o: MentionOption) => {
    setOpen(false);
    onPick({ id: o.id!, owner: o.owner ?? repo.split("/")[0], handle: o.name.split("/").pop()! });
  };
  return (
    // The list hangs from its button, opening under it; it's never wider than the screen.
    <div
      className="relative inline-block"
      onKeyDown={(e) => {
        if (!open) return;
        if (e.key === "Escape") {
          setOpen(false);
          trigger.current?.focus();
        } else if ((e.key === "ArrowDown" || e.key === "ArrowUp") && list.length) {
          e.preventDefault();
          setActive((a) => (a + (e.key === "ArrowDown" ? 1 : -1) + list.length) % list.length);
        } else if (e.key === "Enter" && list[active]) {
          e.preventDefault();
          choose(list[active]);
        }
      }}
    >
      <button
        ref={trigger}
        type="button"
        disabled={disabled}
        aria-haspopup="listbox"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
        className="-ml-1 inline-flex h-7 max-sm:h-9 items-center gap-1.5 rounded-md px-1 text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40"
      >
        <Plus className="size-3.5" /> Delegate to a bot
      </button>
      {open && (
        <div
          ref={root}
          role="listbox"
          aria-label="Delegate to a bot"
          style={{ left: shift, transformOrigin: `${12 - shift}px top` }}
          className="pop pop-in absolute top-full z-50 mt-1 w-[min(300px,calc(100vw-32px))] rounded-xl p-1"
        >
          {bots === undefined ? (
            <p className="px-2.5 py-2 text-[12.5px] text-subtle">
              <span className="shimmer">Finding bots…</span>
            </p>
          ) : list.length === 0 ? (
            <p className="px-2.5 py-2 text-[12.5px] text-subtle">No bot you can hand this to here.</p>
          ) : (
            list.map((o, i) => (
              <div
                key={o.name}
                role="option"
                aria-selected={i === active}
                tabIndex={-1}
                onPointerMove={() => setActive(i)}
                onClick={() => choose(o)}
                onKeyDown={(e) => e.key === "Enter" && choose(o)}
                className={`flex cursor-default items-center gap-2.5 rounded-lg px-2.5 py-1.5 ${i === active ? "bg-fg/[0.06]" : ""}`}
              >
                <LiveBotAvatar owner={o.owner ?? repo.split("/")[0]} handle={o.name.split("/").pop()!} avatar={o.avatar} size={20} />
                <span className="min-w-0 flex-1">
                  <span className="flex items-center gap-1.5">
                    <span className="truncate text-[13px]">{o.display_name}</span>
                    <BotChip />
                  </span>
                  <span className="block truncate text-[11.5px] text-subtle">{o.hold ? `on hold: ${o.hold}` : (o.role ?? `@${o.name}`)}</span>
                </span>
              </div>
            ))
          )}
        </div>
      )}
    </div>
  );
}
