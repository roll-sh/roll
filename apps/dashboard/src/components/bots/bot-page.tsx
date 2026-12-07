import { AppShell } from "@/components/app-shell";
import type { PanelTab } from "@/lib/bots-panel";
import { BotsCrumb, ShrinkButton } from "./expanded";
import { ProfileLink, TeammateBot } from "./teammate";

/**
 * A bot's teammate panel expanded to the window (`/app/bots/{owner}/{handle}`, docs/code/bots.md
 * §10.2): the same view as the panel beside any page, with room. Links from outside the dashboard
 * (pull requests, issues, Slack, mail) land here; Shrink puts it back beside the page.
 */
export function BotPage({ owner, handle, tab }: { owner: string; handle: string; tab: PanelTab }) {
  return (
    <AppShell
      crumb={<BotsCrumb parts={[`@${handle}`]} />}
      actions={
        <>
          <ShrinkButton view={{ kind: "bot", owner, handle, tab }} />
          <ProfileLink owner={owner} handle={handle} />
        </>
      }
    >
      <div className="mx-auto max-w-5xl">
        <TeammateBot owner={owner} handle={handle} tab={tab} form="page" />
      </div>
    </AppShell>
  );
}
