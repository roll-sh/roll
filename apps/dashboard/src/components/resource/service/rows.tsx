import type { ReactNode } from "react";
import { deployStatus } from "@/lib/apps-api";
import { Button } from "../states";
import type { Deploy } from "./data";
import type { Desk } from "./desk";
import type { Effect } from "./numbers";
import { brokenOf, kept, livesOf, runs, titleOf, under, usual } from "./model";
import { GoBack } from "./go-back";
import { At, By, useNow } from "./parts";
import { ago, sha, span } from "./words";

const HOW = { back: "Rolled back", again: "Deployed again", settings: "New settings", promoted: "Promoted" } as const;

/** How one went, in a word and its colour. */
function wentOf(d: Deploy, broken: ReadonlySet<string>): { word?: string; tone: "good" | "busy" | "bad" | "quiet" } {
  if (d.status === "active") return broken.has(d.id) ? { word: "Crashing", tone: "bad" } : { word: "Live", tone: "good" };
  if (broken.has(d.id)) return { word: "Crashed", tone: "bad" };
  if (under(d)) return { word: deployStatus(d.status).label, tone: "busy" };
  switch (d.status) {
    case "failed":
      return { word: "Failed", tone: "bad" };
    case "ready":
      return { word: "Waits to go live", tone: "busy" };
    case "canceled":
      return { word: "Stopped", tone: "quiet" };
    case "superseded":
      return { word: "Skipped for a newer one", tone: "quiet" };
    default:
      return { tone: "quiet" };
  }
}

/** Deployments, a line each: what changed, who and when, and what can be done with it. The whole line opens it. */
export function DeployRows({ desk, deploys, among, open, did, children }: { desk: Desk; /** What the live one changed for whoever uses it. */ did?: Effect; /** What's shown of them. */ deploys: readonly Deploy[]; /** All that are known, when that's more than the newest. */ among?: readonly Deploy[]; open?: string; /** Under the one that's open. */ children?: (d: Deploy) => ReactNode }) {
  const { app, who, visit, asked } = desk;
  const all = among ?? app.deploys.value ?? deploys;
  const broken = brokenOf(app.events.value ?? [], app.name);
  const lives = livesOf(all);
  const moving = deploys.some(under);
  const now = useNow(moving ? 1000 : null);
  return (
    <ul className="ap-deploys">
      {deploys.map((d) => {
        const { title, how } = titleOf(d, all);
        const { word, tone } = wentOf(d, broken);
        const life = lives.get(d.id);
        const by = who(d.person ?? d.actor);
        // Waiting for a yes has no usual time.
        const takes = under(d) && !app.env.value?.approvals ? usual(all, d) : null;
        return (
          <li key={d.id} data-tone={tone} data-open={open === d.id || undefined}>
            <div>
              <i className="ap-dot" data-tone={{ good: "online", busy: "starting", bad: "failed", quiet: "idle" }[tone]} />
              <button type="button" className="ap-what" aria-expanded={children ? open === d.id : undefined} onClick={() => (asked.place === "deployments" ? desk.go({ item: open === d.id ? null : d.id }) : visit("deployments", { item: d.id }))}>
                <strong>{title}</strong>
              </button>
              <div className="ap-line">
                <By who={by} />
                {how && <span>{HOW[how]}</span>}
                {(!how || how === "promoted") && sha(d.revision) && <code>{sha(d.revision)}</code>}
                <At ms={d.created_at}>{ago(d.created_at)}</At>
              </div>
              <span className="ap-went">
                {word && <b>{word}</b>}
                {under(d) ? (
                  <span>
                    {span(now - d.created_at)}
                    {takes ? `, usually ${span(takes)}` : ""}
                  </span>
                ) : (
                  life && !broken.has(d.id) && <span>{life.to === null ? span(now - life.from) : `live for ${span(life.to - life.from)}`}</span>
                )}
              </span>
              <span className="ap-do">
                <Doing d={d} desk={desk} among={all} broken={broken.has(d.id)} />
              </span>
              {did && d.status === "active" && (
                <p className="ap-did" data-bad={(did.worse && now - d.created_at < 86_400_000) || undefined}>
                  {did.text}
                </p>
              )}
              {under(d) && takes && open !== d.id && <u style={{ transform: `scaleX(${Math.min(0.96, (now - d.created_at) / takes)})` }} />}
            </div>
            {open === d.id && children?.(d)}
          </li>
        );
      })}
    </ul>
  );
}

/** The one thing somebody most likely wants from it. */
function Doing({ d, desk, among, broken }: { d: Deploy; desk: Desk; among: readonly Deploy[]; broken: boolean }) {
  const { app, act, rights, promote } = desk;
  if (d.status === "active" && promote && !broken)
    return (
      <Button aria-label="Promote to Production" onClick={promote}>
        Promote
      </Button>
    );
  if (!rights.deploy) return null;
  const busy = (id: string) => ({ disabled: !!app.acting, children: app.acting === id + d.id ? "One moment…" : undefined });
  if (under(d)) return <Button {...busy("cancel:")} onClick={() => void act.cancel(d)}>{busy("cancel:").children ?? "Stop"}</Button>;
  if (d.status === "ready") {
    if (d.release?.state === "waiting") return null;
    return app.env.value?.approvals ? (
      <Button data-main="" {...busy("approve:")} onClick={() => void act.approve(d)}>
        {busy("approve:").children ?? "Approve"}
      </Button>
    ) : (
      <Button data-main="" {...busy("live:")} onClick={() => void act.live(d)}>
        {busy("live:").children ?? "Put live"}
      </Button>
    );
  }
  return kept(d) && !broken && !runs(among, app.env.value?.active?.id, d) && d.status !== "active" ? <GoBack desk={desk} to={d} among={among} /> : null;
}
