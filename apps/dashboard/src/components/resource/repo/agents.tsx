import { lazy, Suspense, useState, type MouseEvent } from "react";
import { Plus } from "lucide-react";
import { ProviderLogo } from "@/components/agents/provider-logo";
import { OFFLINE, threadPill, type ThreadPill } from "@/components/agents/thread-status";
import { useAgentsSnapshot, useHold } from "@/components/agents/use-agents";
import { useAgentsConnection, useDemoParam } from "@/components/agents/use-connection";
import { Link } from "@/components/link";
import { threadsOf } from "@/components/workspace/agents";
import { reachable, type Project, type Request } from "@/lib/agents-api";
import { pendingRequests, providersFor, stranded, type AgentsData } from "@/lib/agents-store";
import { agentsHref, type AgentsView } from "@/lib/agents-surface";
import { automationsFor, useAutomationsState } from "@/lib/automations-store";
import { useTeam, type TeamState } from "@/lib/bots-team";
import { openAgentsWindow } from "@/lib/desktop";
import { useAgentsOwner } from "@/lib/on-space";
import { Button } from "../states";

// The composer and all it needs come with the first click.
const Launch = lazy(() => import("./launch"));

const most = 4;

/** What it wants to know, in its own words. */
const asks = (r: Request) => (r.body.type === "approval" ? r.body.title : (r.body.questions[0]?.question ?? "")).replaceAll("`", "");

/** The agents at work here, as many as the sidebar counts and with the state the Agents page gives them: who waits for an answer first, then who works. */
export function workingOn(data: AgentsData, repos: ReadonlySet<string>) {
  return threadsOf(data, repos)
    .filter((thread) => thread.status !== "idle")
    .map((thread) => {
      const asked = pendingRequests(data, thread.id);
      return { thread, is: threadPill(thread, asked, undefined, false, stranded(data, thread.id))!, asked: asked[0] };
    })
    .sort((a, b) => rank(a) - rank(b));
}
const rank = ({ is, asked }: { is: ThreadPill; asked?: Request }) => (is === OFFLINE ? 3 : asked ? 0 : is.pulse ? 1 : 2);

/**
 * Where the repository is: on a machine that can be reached, if there's one, there on its default
 * branch, since an agent starts from what's checked out, and there where it was used last.
 */
export function checkoutOf(data: AgentsData, repos: ReadonlySet<string>, main: string): { ready?: Project; coming?: string } {
  const all = [...data.projects.values()].filter(({ value: { repo } }) => repo && repos.has(`${repo.owner}/${repo.repo}`));
  const on = (machine: string) => data.machines.get(machine)?.value;
  const ready = all.filter((p) => !p.value.clone_status).sort((a, b) => Number(reachable(on(b.machine))) - Number(reachable(on(a.machine))) || Number(b.value.git?.branch === main) - Number(a.value.git?.branch === main) || b.value.updated_at - a.value.updated_at)[0];
  const coming = all.find((p) => p.value.clone_status?.status === "cloning");
  return { ready: ready?.value, coming: ready || !coming ? undefined : (on(coming.machine)?.name ?? "a machine") };
}

/** A link that opens the desktop app's Agents window there, and is a plain link everywhere else. */
const to = (view: Extract<AgentsView, { kind: "thread" | "canvas" }>, of?: string) => ({
  href: agentsHref(view, undefined, of),
  onClick: (e: MouseEvent) => {
    if (e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey && !of && openAgentsWindow(view)) e.preventDefault();
  },
});

/** The bot whose turn started it. A person who did isn't in what's read, so nothing is said about them. */
const botOf = (team: TeamState, thread: string) =>
  team.bots.find((b) => team.sessions[b.id]?.some((s) => s.live?.agents.some((a) => a.thread === thread)))?.display_name;

/**
 * Whoever looks sees their own agents here, or their organisation's in its space, as the server lets them. It says nothing until those were
 * read, so nothing for somebody who has none to read.
 */
export function Agents({ names, main, writes }: { names: readonly string[]; main: string; writes: boolean }) {
  const demo = useDemoParam();
  const of = useAgentsOwner();
  const { client, services } = useAgentsConnection({ demo, ...of });
  useHold(client);
  const snap = useAgentsSnapshot(client);
  const team = useTeam();
  const [asked, ask] = useState(0);
  const repos = new Set(names);
  const all = snap?.loaded ? workingOn(snap.data, repos) : [];
  const automations = all.length && services?.automations;
  const { threads: automated } = useAutomationsState(client && automations ? automationsFor(client, automations) : null);
  if (!client || !snap?.loaded || snap.errorStatus === 401 || snap.errorStatus === 403 || snap.errorStatus === 404) return null;
  const { data } = snap;
  const { ready, coming } = checkoutOf(data, repos, main);
  if (!writes && !all.length) return null;
  const branch = ready?.git?.branch;
  const on = ready && data.machines.get(data.projects.get(ready.id)!.machine)?.value.name;
  return (
    <section>
      <div className="rr-title">
        <h2>
          Agents <small>{all.length || ""}</small>
        </h2>
        {writes && !coming && (
          <Button onClick={() => ask((n) => n + 1)}>
            <Plus />
            Start an agent
          </Button>
        )}
      </div>
      {!all.length && (
        <p className="rr-quiet">
          {ready ? (branch && branch !== main ? `None are working here. One would start from ${branch}, the branch checked out on ${on ?? "its machine"}.` : "None are working here.") : coming ? `It's being cloned onto ${coming}.` : "None are working here."}
        </p>
      )}
      {asked > 0 && (
        <Suspense>
          <Launch client={client} services={services} demo={demo} of={names[0]} ready={ready?.id} asked={asked} />
        </Suspense>
      )}
      {all.length > 0 && (
        <ul className="rr-list">
          {all.slice(0, most).map(({ thread: t, is, asked }) => {
            const machine = data.threads.get(t.id)?.machine;
            const provider = providersFor(data, machine).find((p) => p.id === t.provider) ?? { id: t.provider, name: t.provider };
            const link = to({ kind: "thread", thread: t.id }, of.owner);
            const by = automated.get(t.id)?.name ?? botOf(team, t.id);
            return (
              <li key={t.id}>
                <ProviderLogo provider={provider} className="size-[18px]" />
                <Link {...link}>
                  <strong>{t.title || "New agent"}</strong>
                  <span>
                    <span className="rr-is" data-tone={is.tone === "accent" ? "busy" : is.tone === "danger" ? "bad" : undefined}>
                      {is.label}
                    </span>
                    {" · "}
                    {by && `By ${by} · `}
                    {(asked && asks(asked)) || (is.pulse && t.activity) || (is.tone === "danger" && t.error) || `On ${(machine && data.machines.get(machine)?.value.name) || "a machine"}`}
                  </span>
                </Link>
                {asked && is !== OFFLINE && (
                  <Link className="rp-button" {...link}>
                    Answer
                  </Link>
                )}
              </li>
            );
          })}
        </ul>
      )}
      {all.length > most && (
        <Link className="rp-place" {...to({ kind: "canvas" }, of.owner)}>
          {all.length - most} more
        </Link>
      )}
    </section>
  );
}
