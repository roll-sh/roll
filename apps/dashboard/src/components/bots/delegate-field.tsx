import { Pencil, Plus, X } from "lucide-react";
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
 * Linear's pattern): a person answers for the issue, a bot does it. Writers assign it to
 * themselves or to anyone who can read the repo, and pick the delegate from the bots they can
 * summon here (a `pop` list with a filter, ↑ ↓ and Enter); either comes off again (a delegate's
 * session stops). Everyone else reads who it is and what it's doing.
 */
export function DelegateField({
  work,
  repo,
  assignee,
  delegate,
  sessions,
  writer,
  canAssign = writer,
  me = null,
  onChanged,
}: {
  work: string;
  repo: string;
  assignee: WorkPerson | null;
  delegate: WorkPerson | null;
  /** The issue's bot sessions: who the delegate is and what it's doing. */
  sessions: readonly SessionSummary[];
  /** May delegate to a bot (a writer, where bots are on). */
  writer: boolean;
  /** May set the assignee (the repo's writers). */
  canAssign?: boolean;
  /** The signed-in person's name, for Assign to me. */
  me?: string | null;
  onChanged: () => void;
}) {
  // The assignee just picked shows at once (undefined: none picked), until the issue says so.
  const [assigning, setAssigning] = useState<string | null | undefined>(undefined);
  useEffect(() => {
    if (assigning !== undefined && (assignee?.name ?? null) === assigning) setAssigning(undefined);
  }, [assigning, assignee]);
  const shownAssignee = assigning === undefined ? (assignee?.name ?? null) : assigning;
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

  const assign = async (person: string | null) => {
    setBusy(true);
    setError(null);
    setAssigning(person);
    try {
      await viewerBots.assign(work, person);
      onChanged();
    } catch (e) {
      setAssigning(undefined);
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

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
      <div className="mt-2 flex min-h-[28px] min-w-0 items-center gap-2">
        {shownAssignee ? (
          <>
            <Portrait name={shownAssignee} size={20} />
            <Link href={`/${encodeURIComponent(shownAssignee)}`} className="truncate text-fg/90 hover:underline">
              {shownAssignee}
            </Link>
            {canAssign && (
              <span className="ml-auto flex shrink-0 items-center">
                <Picker kind="person" repo={repo} onPick={(o) => assign(o.name)} disabled={busy} skip={shownAssignee} reassign />
                <button type="button" disabled={busy} onClick={() => assign(null)} aria-label={`Unassign ${shownAssignee}`} title="Unassign" className={iconBtn}>
                  <X className="size-3.5" />
                </button>
              </span>
            )}
          </>
        ) : canAssign ? (
          <span className="flex min-w-0 flex-wrap items-center gap-x-1 gap-y-0.5">
            <Picker kind="person" repo={repo} onPick={(o) => assign(o.name)} disabled={busy} />
            {me && (
              <button type="button" disabled={busy} onClick={() => assign(me)} className="h-7 max-sm:h-9 rounded-md px-1 text-[12.5px] text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40">
                Assign to me
              </button>
            )}
          </span>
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
                  className={`ml-auto ${iconBtn}`}
                >
                  <X className="size-3.5" />
                </button>
              )}
            </>
          ) : delegate && !picked ? (
            // A delegate whose session this reader can't see: its name is all there is.
            <span className="truncate font-medium text-fg/80">@{delegate.name}</span>
          ) : writer ? (
            <Picker kind="bot" repo={repo} onPick={(o) => set({ id: o.id, owner: o.owner ?? repo.split("/")[0], handle: o.name.split("/").pop()! })} disabled={busy} />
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

const iconBtn = "grid size-6 max-sm:size-9 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40";

const PICKER = {
  bot: { label: "Delegate to a bot", finding: "Finding bots…", none: "No bot you can hand this to here." },
  person: { label: "Assign", finding: "Finding people…", none: "" },
} as const;

/** Bots to delegate to, or people to assign (anyone the repo's mention list knows), filtered as typed. */
/** A person or a bot to pick for `repo` (who can be mentioned there): a `pop` list with a filter. */
export function Picker({ kind, repo, onPick, disabled, skip, reassign = false }: { kind: "bot" | "person"; repo: string; onPick: (o: MentionOption) => void; disabled: boolean; skip?: string; reassign?: boolean }) {
  const [open, setOpen] = useState(false);
  const [q, setQ] = useState("");
  const [found, setFound] = useState<{ q: string; list: MentionOption[] | null } | undefined>(undefined);
  const [active, setActive] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const filter = useRef<HTMLInputElement>(null);
  useDismiss(open, () => setOpen(false), root, trigger);
  // Under its button, moved left only as far as it must to stay 16px inside the screen; the filter
  // takes focus without scrolling (focused where it first lands, it would scroll the page sideways).
  const [shift, setShift] = useState(0);
  useLayoutEffect(() => {
    if (!open || !root.current || !trigger.current) return;
    const at = (trigger.current.parentElement ?? trigger.current).getBoundingClientRect().left;
    setShift(Math.min(0, window.innerWidth - 16 - (at + root.current.offsetWidth)));
    filter.current?.focus({ preventScroll: true });
  }, [open]);
  // The server narrows by name (it answers 20 at most), a beat after typing stops.
  useEffect(() => {
    if (!open) return;
    let live = true;
    const t = setTimeout(
      () =>
        viewerBots.mentionable(repo, q.trim()).then(
          (got) => live && setFound({ q, list: got?.filter((o) => o.kind === kind && o.id && o.name !== skip) ?? null }),
          () => live && setFound({ q, list: null }),
        ),
      found === undefined ? 0 : 150,
    );
    return () => {
      live = false;
      clearTimeout(t);
    };
    // `found` only decides the first read's delay.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, q, repo, kind, skip]);
  useEffect(() => setActive(0), [q]);
  const list = found?.list ?? [];
  const text = PICKER[kind];
  const choose = (o: MentionOption) => {
    setOpen(false);
    setQ("");
    onPick(o);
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
        aria-label={reassign ? "Reassign" : undefined}
        title={reassign ? "Reassign" : undefined}
        onClick={() => setOpen((o) => !o)}
        className={reassign ? iconBtn : "-ml-1 inline-flex h-7 max-sm:h-9 items-center gap-1.5 rounded-md px-1 text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-40"}
      >
        {reassign ? <Pencil className="size-3.5" /> : <><Plus className="size-3.5" /> {text.label}</>}
      </button>
      {open && (
        <div
          ref={root}
          role="listbox"
          aria-label={text.label}
          style={{ left: shift, transformOrigin: `${12 - shift}px top` }}
          className="pop pop-in absolute top-full z-50 mt-1 w-[min(300px,calc(100vw-32px))] rounded-xl p-1"
        >
          <input
            ref={filter}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder={kind === "bot" ? "Find a bot" : "Find a person"}
            aria-label={kind === "bot" ? "Find a bot" : "Find a person"}
            className="mb-1 h-8 w-full rounded-lg bg-transparent px-2.5 text-[13px] text-fg outline-none placeholder:text-subtle"
          />
          {found === undefined ? (
            <p className="px-2.5 py-2 text-[12.5px] text-subtle">
              <span className="shimmer">{text.finding}</span>
            </p>
          ) : list.length === 0 ? (
            <p className="px-2.5 py-2 text-[12.5px] text-subtle">{kind === "bot" ? text.none : q.trim() ? `No one named "${q.trim()}" here.` : "No one to list here."}</p>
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
                {kind === "bot" ? (
                  <LiveBotAvatar owner={o.owner ?? repo.split("/")[0]} handle={o.name.split("/").pop()!} avatar={o.avatar} size={20} />
                ) : (
                  <Portrait name={o.name} size={20} />
                )}
                <span className="min-w-0 flex-1">
                  <span className="flex items-center gap-1.5">
                    <span className="truncate text-[13px]">{o.display_name}</span>
                    {kind === "bot" && <BotChip />}
                  </span>
                  <span className="block truncate text-[11.5px] text-subtle">{o.hold ? `on hold: ${o.hold}` : kind === "bot" ? (o.role ?? `@${o.name}`) : `@${o.name}`}</span>
                </span>
              </div>
            ))
          )}
        </div>
      )}
    </div>
  );
}
