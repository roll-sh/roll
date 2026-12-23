import { useLocation, useNavigate } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { AppShell } from "@/components/app-shell";
import { shrinkTeammate, turnOfHash, type PanelPane } from "@/lib/bots-panel";
import type { SettingsGroup } from "./bot-settings";
import { TeammateBot } from "./teammate";

/**
 * A bot's teammate panel expanded to the window (`/dashboard/bots/{owner}/{handle}`, docs/code/bots.md
 * §10.2): the viewer's conversation with it on one side and, where the window has room, a live canvas
 * of what it and its agents are doing on the other, a line between them that drags. Its name is in that header, so the
 * frame's crumb says only "Bots". The profile slides in from the right (`?settings=<group>` opens it
 * at that group). Links from outside the dashboard
 * (pull requests, issues, Slack, mail) land here; Shrink puts it back beside the page.
 */
export function BotPage({ owner, handle, settings }: { owner: string; handle: string; settings?: SettingsGroup }) {
  const navigate = useNavigate();
  const here = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  const turn = turnOfHash(useLocation({ select: (l) => l.hash ?? "" }));
  const [pane, setPane] = useState<{ pane: PanelPane; group?: string }>(settings ? { pane: "profile", group: settings } : { pane: "chat" });
  useEffect(() => {
    if (settings) setPane({ pane: "profile", group: settings });
  }, [settings]);
  return (
    <AppShell crumb={<span className="text-muted">Bots</span>} bleed>
      <div className="absolute inset-0 flex flex-col">
        <TeammateBot
          owner={owner}
          handle={handle}
          pane={pane.pane}
          group={pane.group}
          turn={turn}
          form="page"
          onPane={(p, group) => setPane({ pane: p, group })}
          onShrink={() => shrinkTeammate({ kind: "bot", owner, handle, ...(pane.pane !== "chat" ? { pane: pane.pane, group: pane.group } : {}) }, here, (href) => void navigate({ href }))}
        />
      </div>
    </AppShell>
  );
}
