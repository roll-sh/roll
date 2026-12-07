import { useLocation, useNavigate } from "@tanstack/react-router";
import { LucideProvider, X } from "lucide-react";
import { useInbox } from "@/lib/bots-inbox";
import { closeTeammate, expandTeammate, setPanelPane, setPanelSession, type PanelView } from "@/lib/bots-panel";
import { NeedsYouList } from "./needs-you";
import { TeammateBot } from "./teammate";

/**
 * What the teammate panel shows (docs/code/bots.md §10.2), in its frame (`TeammateHost`): one bot
 * (`TeammateBot` in its dock form, whose header holds history, "…" and close) or Needs you.
 * Switching what it shows crossfades in place; the frame stays put.
 */
export function TeammatePanel({ view }: { view: PanelView }) {
  const navigate = useNavigate();
  const here = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  const expand = (v: PanelView) => void navigate({ href: expandTeammate(v, here) });
  const key = view.kind === "inbox" ? "inbox" : `${view.owner}/${view.handle}`.toLowerCase();
  return (
    <LucideProvider strokeWidth={1.5}>
      <div key={key} className="bot-arrive flex min-h-0 flex-1 flex-col">
        {view.kind === "inbox" ? (
          <Inbox />
        ) : (
          <TeammateBot
            owner={view.owner}
            handle={view.handle}
            session={view.session}
            pane={view.pane ?? "chat"}
            form="dock"
            onSession={setPanelSession}
            onPane={setPanelPane}
            onClose={closeTeammate}
            onExpand={(session) => expand({ kind: "bot", owner: view.owner, handle: view.handle, session: session || undefined })}
          />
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
      <header className="flex h-14 shrink-0 items-center gap-2 border-b border-line pr-2 pl-4">
        <h2 className="flex flex-1 items-baseline gap-2 text-[14.5px] font-semibold tracking-[-0.025em]">
          Needs you
          {n > 0 && <span className="font-mono text-[12.5px] font-normal tracking-normal text-accent tabular-nums">{n}</span>}
        </h2>
        <button type="button" onClick={closeTeammate} aria-label="Close" title="Close (Esc)" className="grid size-8 place-items-center rounded-lg text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
          <X className="size-4" />
        </button>
      </header>
      <div className="@container min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 py-3">
        <NeedsYouList dense />
      </div>
    </>
  );
}
