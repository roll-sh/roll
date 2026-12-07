import { useLocation, useNavigate } from "@tanstack/react-router";
import { LucideProvider, Maximize2, X } from "lucide-react";
import { useInbox } from "@/lib/bots-inbox";
import { closeTeammate, expandTeammate, type PanelView } from "@/lib/bots-panel";
import { NeedsYouList } from "./needs-you";
import { TeammateBot } from "./teammate";

const icon = "grid size-7 place-items-center rounded-md text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60";

/**
 * What the teammate panel shows (docs/code/bots.md §10.2), in its frame (`TeammateHost`): one bot
 * (`TeammateBot` in its dock form) or Needs you, with Expand (the same thing filling the window, at
 * its own address) and Close at the top right. Switching what it shows crossfades in place; the
 * frame stays put.
 */
export function TeammatePanel({ view }: { view: PanelView }) {
  const navigate = useNavigate();
  const here = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  const expand = (v: PanelView) => void navigate({ href: expandTeammate(v, here) });
  const key = view.kind === "inbox" ? "inbox" : `${view.owner}/${view.handle}`.toLowerCase();
  return (
    <LucideProvider strokeWidth={1.5}>
      <div className="absolute top-3 right-3 z-10 flex items-center gap-0.5">
        <button type="button" onClick={() => expand(view)} aria-label="Expand" title="Expand to the window" className={icon}>
          <Maximize2 className="size-3.5" />
        </button>
        <button type="button" onClick={closeTeammate} aria-label="Close" title="Close (Esc)" className={icon}>
          <X className="size-4" />
        </button>
      </div>
      <div key={key} className="bot-arrive flex min-h-0 flex-1 flex-col">
        {view.kind === "inbox" ? (
          <Inbox />
        ) : (
          <TeammateBot owner={view.owner} handle={view.handle} tab={view.tab ?? "now"} session={view.session} form="dock" onExpand={(session) => expand({ ...view, tab: "now", session })} />
        )}
      </div>
    </LucideProvider>
  );
}

function Inbox() {
  const inbox = useInbox(true);
  const n = inbox.items.length;
  return (
    <>
      <header className="shrink-0 border-b border-line px-4 pt-4 pb-3">
        <h2 className="flex items-baseline gap-2 text-[16px] font-semibold tracking-[-0.03em]">
          Needs you
          {n > 0 && <span className="font-mono text-[13px] font-normal tracking-normal text-accent tabular-nums">{n}</span>}
        </h2>
        <p className="mt-0.5 pr-16 text-[12.5px] text-muted">What bots wait on you for, oldest first. Answer here and it goes on at once.</p>
      </header>
      <div className="@container min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 py-3">
        <NeedsYouList dense />
      </div>
    </>
  );
}
