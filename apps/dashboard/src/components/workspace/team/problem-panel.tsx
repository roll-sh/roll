import { useMemo, useRef, useState } from "react";
import { ChevronRight } from "lucide-react";
import { Link } from "@/components/link";
import { appsApi, canPassAlerts, type AppEvent, type OpenAlert } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { ApiError, callQuiet } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { canOf } from "../../resource/page";
import { searchOf } from "../../resource/address";
import { Face } from "../../resource/face";
import { bareDeploy, type Deploy } from "../../resource/service/data";
import { causeOf } from "../../resource/service/model";
import { Repair } from "../../resource/service/repair";
import { envName, stamp } from "../../resource/service/words";
import { ofAudit, ofDeploys } from "./did";
import { useMe, useMyHandle } from "./news";
import { openTeam } from "./open";
import { At, Line, More, Of, Share, Shut, Unheard, useCards } from "./parts";
import { alertPath, giveBack, long, pastOf, storyOf, take, quiet, takersOf, useProblems, wrongOf } from "./problem";
import { useRuns } from "./runs";
import { useNames, takerOf } from "./who";
// The repair's button and question look as on the app's own page: service.css changes what's in values.css.
import "../../resource/resource.css";
import "../../resource/values.css";
import "../../resource/service/service.css";

const EVERY = 30_000;
/** What's wrong with an app, who's on it, and what was done to it around then. */
export default function ProblemPanel({ project, card, alert, close, gone, page, show = (alert) => openTeam({ what: "problem", card, alert }) }: { project: WorkspaceProject; card: string; /** The one it was opened for, from a link perhaps. */ alert: string; close: () => void; /** On the app's own page, which has a head of its own and is what "Open" would open. */ page?: boolean; /** Shows another of its problems. */ show?: (alert: string) => void; /** After its page was opened, where this is in its way. */ gone?: () => void }) {
  const id = card.slice(card.indexOf(":") + 1);
  const me = useMe();
  const mine = useMyHandle();
  const app = useCards(project)(card);
  const { of, known, error, again } = useProblems(project);
  const now = of.get(card);
  const runs = useRuns();
  /** The one it was opened for still says what it was once it's over, here or behind a link. */
  const seen = useRef<OpenAlert>(undefined);
  seen.current = now?.find((a) => a.id === alert) ?? seen.current;
  const past = useKnown<OpenAlert>(known && !now?.some((a) => a.id === alert) ? alertPath(project.id, alert) : null, { read: () => callQuiet(alertPath(project.id, alert)) });
  const gonePast = past.error instanceof ApiError && past.error.status === 404;
  const ended = known && !now?.some((a) => a.id === alert) ? (past.value ?? seen.current) : undefined;
  const over = known && !!ended;
  /** What's told: the one that was asked for, by itself once it's over, else with whatever else is wrong. */
  const all = useMemo(() => (ended ? [ended] : now?.some((a) => a.id === alert) ? [...now].sort((a, b) => Number(b.id === alert) - Number(a.id === alert)) : []), [now, ended, alert]);
  const others = ended || gonePast ? (now ?? []) : [];
  const audit = useKnown<AppEvent[]>(runs ? `/v1/apps/projects/${encodeURIComponent(project.id)}/activity?service=${encodeURIComponent(id)}&limit=100` : null, { every: EVERY });
  const deploys = useKnown<Deploy[]>(runs ? `deploys of ${id}` : null, { every: EVERY, read: () => appsApi.serviceDeploys(id).then((d) => d.map(bareDeploy)) });
  const did = useMemo(() => [...(audit.value ?? []).map(ofAudit), ...ofDeploys(deploys.value ?? [])], [audit.value, deploys.value]);
  const names = useNames(project, did);
  const story = useMemo(() => (all.length ? storyOf(did, all) : []), [did, all]);
  const [wrong, setWrong] = useState("");
  const [busy, setBusy] = useState(false);
  const may = canOf("service", project.role).manage;
  const takers = takersOf(all).map((by) => takerOf(by, names, me, mine));
  /** Whoever else has it, by name. */
  const elsewhose = takers.filter((t) => !t.me).map((t) => t.name).join(" and ");
  const heard = (audit.value || audit.error) && (deploys.value || deploys.error);
  const unheard = [...(audit.error && !audit.value ? [`${app.name}'s settings`] : []), ...(deploys.error && !deploys.value ? [`${app.name}'s deployments`] : [])];
  const to = (more: Record<string, string | undefined>) => `/dashboard/projects/${encodeURIComponent(project.id)}${searchOf({ card, env: all[0]?.environment === "production" ? undefined : all[0]?.environment, ...more })}`;
  /** Whether both lists reach back to the day before it began. */
  const far = [audit.value?.map((e) => e.at), deploys.value?.map((d) => d.created_at)].every((ats) => !ats || ats.length < 100 || ats.at(-1)! <= all[0]?.opened_at - 86_400_000);
  const failed = all[0]?.kind === "deploy.failed" ? story.flatMap((t) => ("began" in t && t.by ? [t.by.id] : []))[0] : undefined;

  /** What helps, as the app's own page says it. There it's on the page already. */
  const { after, fix } = !page && !over && all[0] && audit.value && deploys.value ? causeOf(all[0], deploys.value, audit.value) : {};

  const press = async (what: () => Promise<{ wrong?: string }>) => {
    setWrong("");
    setBusy(true);
    const { wrong: no } = await what();
    setBusy(false);
    if (no) setWrong(no);
  };

  return (
    <>
      {!page && (
      <h2 className="tw-head">
        <Face kind={app.kind} size={20} /> {app.name}
        {all.length > 0 && <Share project={project.id} open={{ what: "problem", card, alert: (now?.find((a) => a.id === alert) ?? all[0]).id }} />}
        <Shut close={close} />
      </h2>
      )}
      {others.map((a) => (
        <button key={a.id} type="button" className="tw-now" onClick={() => show(a.id)}>
          <i /> <span>Now: {wrongOf(a, app.name)}</span> <ChevronRight size={14} strokeWidth={1.5} />
        </button>
      ))}
      {runs === false ? (
        <p className="tw-say">Apps are turned off here.</p>
      ) : !all.length ? (
        error || (past.error && !gonePast) ? (
          <div className="tw-say">
            <p>Couldn&apos;t read what&apos;s wrong with {app.name}.</p>
            <button type="button" className="tw-small" onClick={() => void (error ? again() : past.again())}>
              Try again
            </button>
          </div>
        ) : gonePast ? (
          <p className="tw-say">{others.length ? "That one is over." : `Nothing is wrong with ${app.name} now.`} What was wrong is kept for 30 days after it&apos;s over.</p>
        ) : (
          <div className="tw-wait" aria-busy="true" aria-label="Loading">
            <i />
            <i />
          </div>
        )
      ) : (
        <>
          <div className="tw-wrongs" role="status">
            {all.map((a) => (
              <p key={a.id} data-over={over || undefined}>
                <strong>{(over ? pastOf : wrongOf)(a, app.name)}</strong>
                <small>
                  {over ? (a.closed_at ? `Over after ${long(a.closed_at - a.opened_at)}` : "It's over") : quiet(a) ? "No crash since then. This closes by itself once it has stayed up." : `For ${long(Date.now() - a.opened_at)}`}
                  {a.environment !== "production" && `, in ${envName(a.environment)}`}
                </small>
              </p>
            ))}
          </div>
          {(after || (fix && may)) && (
            <div className="tw-fix">
              {after && <span>{after}</span>}
              {fix && may && app.here && (fix.do === "place" ? (
                <Link className="tw-small tw-solid" href={to({ place: fix.place, item: fix.item })} onClick={gone}>
                  {fix.name}
                </Link>
              ) : (
                <Repair project={project} service={id} env={all[0].environment} fix={fix} />
              ))}
            </div>
          )}
          {over ? (
            <div className="tw-taker">
              {takers.length ? <Of who={takers[0].who} size={22} person /> : <i />}
              <span>{takers.length ? `${takers[0].name} had it` : "Nobody took it"}</span>
            </div>
          ) : (
            <div className="tw-taker">
              {takers.length ? (
                <>
                  <Of who={takers[0].who} size={22} person />
                  <span>{takers.length > 1 ? `${takers.map((t) => t.name).join(" and ")} are on it` : `${takers[0].name} ${takers[0].me ? "are" : "is"} on it`}</span>
                  {may && me && canPassAlerts() && (
                    <button type="button" className="tw-small" disabled={busy} title={elsewhose ? `${elsewhose} ${takers.filter((t) => !t.me).length > 1 ? "are" : "is"} told by mail` : "Nobody is on it then"} onClick={() => void press(() => (elsewhose ? take(project.id, all, me, true) : giveBack(project.id, all, me)))}>
                      {elsewhose ? "Take it over" : "Give it back"}
                    </button>
                  )}
                </>
              ) : (
                <>
                  <i />
                  <span>Nobody is on it</span>
                  {may && (
                    <button type="button" className={`tw-small ${fix ? "" : "tw-solid"}`} disabled={busy} onClick={() => void press(() => take(project.id, all, me))}>
                      Take it
                    </button>
                  )}
                </>
              )}
              {wrong && (
                <p role="alert" className="tw-wrong">
                  {wrong}
                </p>
              )}
            </div>
          )}
          {heard ? (
            <ol className="tw-story">
              {!story.some((t) => "did" in t && t.at <= all[0].opened_at) && !unheard.length && <li className="tw-none">{far ? `Nobody changed ${app.name} in the day before` : `What was done to ${app.name} before is further back than this list`}</li>}
              {story.map((t) =>
                "did" in t ? (
                  <li key={t.did.id}>
                    <div>
                      <Line d={t.did} names={names} />
                      <More d={t.did} />
                    </div>
                    <At ms={t.at} />
                  </li>
                ) : "over" in t ? (
                  <li key="over">
                    <span className="tw-said tw-good">It was over</span>
                    <At ms={t.at} />
                  </li>
                ) : "took" in t ? (
                  <li key={"took" + t.at}>
                    <span className="tw-said">{`${takerOf(t.took, names, me, mine).name} took it`}</span>
                    <At ms={t.at} />
                  </li>
                ) : (
                  <li key={t.began.id} data-began="">
                    {t.by ? <Line d={t.by} names={names} /> : <span className="tw-said tw-bad">{t.began.kind === "crash_loop" ? "Began to crash" : wrongOf(t.began, app.name)}</span>}
                    <time dateTime={new Date(t.at).toISOString()}>
                      {stamp(t.at)}
                      {t.later !== undefined && t.later >= 60_000 && <small>{long(t.later)} later</small>}
                    </time>
                  </li>
                ),
              )}
            </ol>
          ) : (
            <div className="tw-wait" aria-busy="true" aria-label="Loading">
              <i />
              <i />
            </div>
          )}
          <Unheard of={unheard} again={() => void Promise.all([audit.again(), deploys.again()])} />
          {app.here && (
            <>
              <Link className="tw-foot" href={failed ? to({ place: "logs", show: "build", item: failed }) : to({ place: "logs", end: String(all[0].opened_at) })} onClick={gone}>
                {failed ? "Its build log" : `Its log at ${stamp(all[0].opened_at)}`} <ChevronRight size={14} strokeWidth={1.5} />
              </Link>
              {!page && (
                <Link className="tw-foot" href={to({})} onClick={gone}>
                  Open {app.name} <ChevronRight size={14} strokeWidth={1.5} />
                </Link>
              )}
            </>
          )}
        </>
      )}
    </>
  );
}
