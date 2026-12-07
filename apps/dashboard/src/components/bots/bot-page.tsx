import { useState } from "react";
import { AppShell } from "@/components/app-shell";
import type { PanelPane } from "@/lib/bots-panel";
import type { SettingsGroup } from "./bot-settings";
import { BotsCrumb, ShrinkButton } from "./expanded";
import { TeammateBot } from "./teammate";

/**
 * A bot's teammate panel expanded to the window (`/app/bots/{owner}/{handle}`, docs/code/bots.md
 * §10.2): the same chat as the panel beside any page, with its settings beside it where there's
 * room. Links from outside the dashboard (pull requests, issues, Slack, mail) land here; Shrink
 * puts it back beside the page.
 */
export function BotPage({ owner, handle, settings }: { owner: string; handle: string; settings?: SettingsGroup }) {
  const [session, setSession] = useState<string | undefined>(undefined);
  const [pane, setPane] = useState<PanelPane>(settings ? "settings" : "chat");
  return (
    <AppShell crumb={<BotsCrumb parts={[`@${handle}`]} />} actions={<ShrinkButton view={{ kind: "bot", owner, handle, session: session || undefined }} />} wide>
      <div className="mx-auto max-w-6xl">
        <TeammateBot
          owner={owner}
          handle={handle}
          session={session}
          pane={pane}
          form="page"
          settings={settings}
          onSession={(id) => {
            setSession(id);
            setPane("chat");
          }}
          onPane={setPane}
        />
      </div>
    </AppShell>
  );
}
