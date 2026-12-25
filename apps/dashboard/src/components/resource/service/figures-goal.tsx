import { useState } from "react";
import { appsApi, type Slo, type SloIndicator, type SloReport } from "@/lib/apps-api";
import { formatCount } from "@/lib/format-count";
import { showNotice } from "@/lib/notice";
import { Button } from "../states";
import type { Desk } from "./desk";
import { kept, roomOf, routeName, sayGoal, time } from "./figures";
import { Answer } from "./figures-parts";
import type { Figures } from "./figures-read";
import { Field, InPlace } from "./settings-parts";

/** How many of its requests should go well, how many did, and what's left before that's missed. */
export function Goal({ desk, figures, report }: { desk: Desk; figures: Figures; report?: SloReport }) {
  const [edit, setEdit] = useState(false);
  const { app, rights } = desk;
  const set = figures.run?.slo;
  const save = async (slo: Slo | null, was: Slo | null, say: string) => {
    const done = await app.act("goal", "Couldn't save its goal", () => appsApi.update(app.id, { run: { slo } }));
    if (done) void figures.goal.again();
    if (done) showNotice({ text: say, action: { label: "Undo", run: () => void save(was, slo, "It's as it was") } });
    return done;
  };
  const form = (
    <InPlace
      verb="Save"
      close={() => setEdit(false)}
      under="Counted over the last 28 days, from the next deploy on. A request goes well when it's answered without a 5xx."
      save={async (said) => {
        const objective = Number(said("share").replace(",", ".").replace("%", ""));
        if (!(objective >= 90 && objective <= 99.999)) return "Between 90 and 99.999";
        const ms = said("ms");
        const latency_ms = ms ? Math.round(Number(ms)) : undefined;
        if (latency_ms !== undefined && !(latency_ms >= 1 && latency_ms <= 60_000)) return "Between 1 and 60,000 ms";
        await save({ ...set, objective, latency_ms }, set ?? null, "Saved. It counts from the next deploy on");
      }}
    >
      <Field name="share" says="99.9" inputMode="decimal" defaultValue={set?.objective ?? "99.9"} aria-label="Share that should go well, in %" autoFocus />
      <span>% go well, each within</span>
      <Field name="ms" says="any time" inputMode="numeric" defaultValue={set?.latency_ms ?? ""} aria-label="Within this many ms" />
      <span>ms</span>
    </InPlace>
  );
  if (!set && !report?.slo)
    return (
      <div className="an-off">
        <h2>How many of its requests should go well?</h2>
        <p>With a goal, such as 99.9%, this says how many did, and how many may still fail before it&apos;s missed. Somebody is told when they fail much faster than that.</p>
        {rights.service ? edit ? form : <Button onClick={() => setEdit(true)}>Set a goal</Button> : <p>It takes somebody who can change the app in every environment to set one.</p>}
      </div>
    );
  const slo = report?.slo ?? set!;
  const lines = [{ name: "Got an answer", of: report?.availability, goal: slo.objective }, ...(slo.latency_ms ? [{ name: `Within ${time(slo.latency_ms)}`, of: report?.latency ?? undefined, goal: slo.objective }] : [])];
  return (
    <>
      {report && <Answer said={report.slo ? sayGoal(report) : { title: `Its goal is ${slo.objective}%`, text: "It counts from the next deploy on." }} />}
      <ul className="an-goal">
        {lines.map((l) => (
          <Kept key={l.name} {...l} />
        ))}
      </ul>
      {!!report?.routes?.length && (
        <>
          <h3>Routes with a goal of their own</h3>
          <ul className="an-goal">
            {report.routes.map((r) => (
              <Kept key={(r.method ?? "") + r.route} name={routeName({ method: r.method ?? "Any", route: r.route })} of={r.availability} goal={r.objective} />
            ))}
          </ul>
        </>
      )}
      <div className="an-foot">
        {rights.service &&
          (edit ? (
            form
          ) : (
            <>
              <Button onClick={() => setEdit(true)}>Change the goal</Button>
              <button type="button" className="an-link" disabled={!!app.acting} onClick={() => void save(null, set ?? null, "It has no goal any more")}>
                Take it away
              </button>
            </>
          ))}
      </div>
    </>
  );
}
function Kept({ name, of, goal }: { name: string; of?: SloIndicator; goal: number }) {
  const left = of?.budget_left ?? null;
  return (
    <li data-bad={(left !== null && left < 0) || undefined}>
      <span>{name}</span>
      <b>{of?.sli == null ? "–" : kept(of.sli)}</b>
      <div className="an-room" role="img" aria-label={left === null ? "Not measured" : `${Math.max(0, Math.round(left * 100))}% of the room is left`}>
        <i style={{ transform: `scaleX(${left === null ? 0 : Math.max(0, Math.min(1, left))})` }} />
      </div>
      <em>{!of || left === null ? "Not measured" : left < 0 ? `${formatCount(of.bad - Math.floor(of.total * (1 - goal / 100)))} too many failed` : `${formatCount(roomOf(of, goal))} more may fail`}</em>
    </li>
  );
}
