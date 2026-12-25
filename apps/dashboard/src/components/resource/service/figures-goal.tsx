import { useState, type ReactNode } from "react";
import { X } from "lucide-react";
import { appsApi, type RouteSlo, type Slo, type SloIndicator, type SloReport } from "@/lib/apps-api";
import { formatCount } from "@/lib/format-count";
import { showNotice } from "@/lib/notice";
import { AddButton } from "../settings";
import { Button } from "../states";
import type { Desk } from "./desk";
import { kept, roomOf, sayGoal, time, windowOf } from "./figures";
import { Answer } from "./figures-parts";
import type { Figures } from "./figures-read";
import { Field, InPlace, Method } from "./settings-parts";

/** What somebody typed of a goal, or what's wrong with it. */
function goalOf(said: (field: string) => string): Pick<Slo, "objective" | "latency_ms"> | string {
  const objective = Number(said("share").replace(",", ".").replace("%", ""));
  if (!(objective >= 90 && objective <= 99.999)) return "Between 90 and 99.999";
  const ms = said("ms");
  const latency_ms = ms ? Math.round(Number(ms)) : undefined;
  if (latency_ms !== undefined && !(latency_ms >= 1 && latency_ms <= 60_000)) return "Between 1 and 60,000 ms";
  return { objective, latency_ms };
}
const Goes = ({ of, first }: { of?: Pick<Slo, "objective" | "latency_ms">; first?: boolean }) => (
  <>
    <Field name="share" says="99.9" inputMode="decimal" defaultValue={of?.objective ?? "99.9"} aria-label="Share that should go well, in %" autoFocus={first} />
    <span>% go well, each within</span>
    <Field name="ms" says="any time" inputMode="numeric" defaultValue={of?.latency_ms ?? ""} aria-label="Within this many ms" />
    <span>ms</span>
  </>
);
const nameOf = (r: Pick<RouteSlo, "method" | "route">) => [r.method, r.route].filter(Boolean).join(" ");

/** How many of its requests should go well, how many did, and what's left before that's missed. */
export function Goal({ desk, figures, report }: { desk: Desk; figures: Figures; report?: SloReport }) {
  const [edit, setEdit] = useState(false);
  const [adds, setAdds] = useState(false);
  const [method, only] = useState("");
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
      under="It counts from the next deploy on. A request goes well when it's answered without a 5xx."
      save={async (said) => {
        const goal = goalOf(said);
        if (typeof goal === "string") return goal;
        const window_days = Math.round(Number(said("days")));
        if (!(window_days >= 1 && window_days <= 60)) return "Between 1 and 60 days";
        if (!(await save({ ...set, ...goal, window_days }, set ?? null, "Saved. It counts from the next deploy on"))) return "It may not be saved";
      }}
    >
      <Goes of={set} first />
      <span>over the last</span>
      <Field name="days" says="28" inputMode="numeric" defaultValue={set?.window_days ?? 28} aria-label="Over this many days" />
      <span>days</span>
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
  const routes = set?.routes ?? [];
  const lines = [{ name: "Got an answer", of: report?.availability, goal: slo.objective }, ...(slo.latency_ms ? [{ name: `Within ${time(slo.latency_ms)}`, of: report?.latency ?? undefined, goal: slo.objective }] : [])];
  return (
    <>
      {report && <Answer said={report.slo ? sayGoal(report) : { title: `Its goal is ${slo.objective}%`, text: "It counts from the next deploy on." }} />}
      <ul className="an-goal">
        {lines.map((l) => (
          <Kept key={l.name} {...l} />
        ))}
      </ul>
      {(rights.service || routes.length > 0) && set && (
        <>
          <h3>Routes with a goal of their own</h3>
          {routes.length > 0 && (
            <ul className="an-goal" data-may={rights.service || undefined}>
              {routes.map((r) => {
                const is = report?.routes?.find((x) => nameOf(x) === nameOf(r));
                return (
                  <Kept key={nameOf(r)} name={`${nameOf(r)}, ${r.objective}%${r.latency_ms ? ` within ${time(r.latency_ms)}` : ""}`} of={is?.availability} goal={r.objective} waits={!is}>
                    {rights.service && (
                      <button type="button" className="ls-remove" aria-label={`Take ${nameOf(r)}'s goal away`} title="Take it away" disabled={!!app.acting} onClick={() => void save({ ...set, routes: routes.filter((x) => x !== r) }, set, `${nameOf(r)} has no goal of its own any more`)}>
                        <X />
                      </button>
                    )}
                  </Kept>
                );
              })}
            </ul>
          )}
          {rights.service &&
            routes.length < 5 &&
            (adds ? (
              <InPlace
                close={() => setAdds(false)}
                under={`Counted over the same ${windowOf(set)}, from the next deploy on. One that's there already gets the new goal.`}
                save={async (said) => {
                  const goal = goalOf(said);
                  const route = said("route");
                  if (!route.startsWith("/")) return "A route starts with /";
                  if (typeof goal === "string") return goal;
                  const next: RouteSlo = { route, ...(method && { method }), ...goal };
                  if (!(await save({ ...set, routes: [...routes.filter((x) => nameOf(x) !== nameOf(next)), next] }, set, "Saved. It counts from the next deploy on"))) return "It may not be saved";
                }}
              >
                <Method value={method} onChange={only} />
                <Field name="route" says="/checkout" wide autoFocus required />
                <Goes />
              </InPlace>
            ) : (
              <AddButton onClick={() => setAdds(true)}>Add a route</AddButton>
            ))}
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
function Kept({ name, of, goal, waits, children }: { name: string; of?: SloIndicator; goal: number; /** It isn't counted yet. */ waits?: boolean; children?: ReactNode }) {
  const left = of?.budget_left ?? null;
  return (
    <li data-bad={(left !== null && left < 0) || undefined}>
      <span>{name}</span>
      <b>{of?.sli == null ? "–" : kept(of.sli)}</b>
      <div className="an-room" role="img" aria-label={left === null ? "Not measured" : `${Math.max(0, Math.round(left * 100))}% of the room is left`}>
        <i style={{ transform: `scaleX(${left === null ? 0 : Math.max(0, Math.min(1, left))})` }} />
      </div>
      <em>{waits ? "From the next deploy on" : !of || left === null ? "Not measured" : left < 0 ? `${formatCount(of.bad - Math.floor(of.total * (1 - goal / 100)))} too many failed` : `${formatCount(roomOf(of, goal))} more may fail`}</em>
      {children}
    </li>
  );
}
