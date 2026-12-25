import { useState } from "react";
import { Ban, Pause, Play } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { saving, setKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { call } from "@/lib/roll-api";
import type { Queue } from "@/lib/tasks-api";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Button } from "../states";
import { failing, over, usePaused, useQueues, useTasks, type Fn } from "./data";
import { useQueue } from "./messages";
import { Strip, To } from "./overview";
import { Find } from "./pick";
import { Fact } from "./run";
import { blank } from "./start";
import { rulesOf, said, since, startOf, stopOf } from "./words";

function usePause() {
  const { base, act, functions } = useTasks();
  const queues = useQueues(base);
  const { pause: hold } = useQueue();
  const paused = usePaused();
  const list = `${base}/functions`;
  // Its queue is paused and resumed with it.
  const show = (id: string, paused: boolean) => {
    setKnown<Fn[]>(list, (all) => all.map((f) => (f.id === id ? { ...f, paused } : f)));
    setKnown<Queue[]>(`${base}/queues`, (all) => all.map((q) => (q.name === `fn:${id}` ? { ...q, paused } : q)));
  };
  const pause = async (id: string, paused: boolean, undone = false) => {
    show(id, paused);
    if (!(await act(id, `${id} wasn't ${paused ? "paused" : "resumed"}`, () => saving(list, () => call("POST", `${list}/${encodeURIComponent(id)}/${paused ? "pause" : "resume"}`))))) return show(id, !paused);
    void functions.again();
    void queues.again();
    showNotice({ text: paused ? `${id} is paused. Its runs wait, and events and the schedules in its code don't start new ones.` : `${id} is on again`, action: undone ? undefined : { label: "Undo", run: () => void pause(id, !paused, true) } });
  };
  /** Paused, its button resumes what is: a queue that was paused by hand alone, or the whole function. */
  const toggle = (f: Fn) => {
    const own = paused(f) === "queue" && queues.value?.find((q) => q.name === `fn:${f.id}`);
    void (own ? hold(own, false) : pause(f.id, !f.paused));
  };
  return { paused, toggle };
}
const meanwhile = "Events and the schedules in its code don't start it, and what comes meanwhile isn't made up for. Runs that aren't over wait, and so do new ones started by hand or by another schedule.";
const onlyQueue = "Only its queue is. Events and schedules still start runs, and all of them wait.";
/** Time goes on for a run that waits. */
const limited = ({ timeouts: t }: Fn) => (t?.start_ms || t?.finish_ms ? " A time limit in its code still counts, and ends them." : "");

/** Everything the apps brought, those that fail first. */
export function Functions() {
  const { fns, latest, busy } = useTasks();
  const { can } = useOpenCard();
  const { asked } = usePageAddress();
  const [term, find] = useState("");
  const { paused, toggle } = usePause();
  const word = term.trim().toLowerCase();
  const of = latest.value?.of ?? {};
  const list = fns.filter((f) => !word || `${f.id} ${startOf(f)} ${f.app_id}`.toLowerCase().includes(word)).sort((a, b) => Number(!!failing(b)) - Number(!!failing(a)) || a.id.localeCompare(b.id));
  return (
    <div className="tk">
      <div className="tk-top">
        <h2>
          Functions <small>{fns.length || ""}</small>
        </h2>
        {fns.length > 8 && <Find value={term} set={find} label="Find a function" />}
      </div>
      {list.length ? (
        <ul className="tk-table">
          {list.map((f) => {
            const [last] = of[f.id] ?? [];
            return (
              <li key={f.id} data-off={!!paused(f) || undefined} data-here={asked.item === f.id || undefined}>
                <To className="tk-fn" change={{ item: f.id }} aria-current={asked.item === f.id || undefined}>
                  <strong>{f.id}</strong>
                  <span>{startOf(f)}</span>
                </To>
                <span>{f.app_id}</span>
                <span data-bad={failing(f) ? "" : undefined}>{paused(f) ? "Paused" : failing(f) ? stopOf(f.last?.stopped, false, false) : last && !over(last) ? said[last.status] : f.last ? `Ran ${since(f.last.at)}` : ""}</span>
                {can.change && (
                  <span className="tk-does">
                    <button className="rp-place" disabled={busy === f.id || busy === `fn:${f.id}`} onClick={() => toggle(f)}>
                      {paused(f) ? "Resume" : "Pause"}
                    </button>
                  </span>
                )}
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="tk-quiet tk-none">{word ? `Nothing here is called ${term.trim()}.` : <>No app has brought a function yet. <To change={{ place: "settings" }}>Add one</To> by its address.</>}</p>
      )}
    </div>
  );
}

export function OneFunction({ id }: { id: string }) {
  const { base, fns, latest, act, busy, begin } = useTasks();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  const { paused, toggle } = usePause();
  const f = fns.find((x) => x.id === id);
  const off = f && paused(f);
  const runs = latest.value?.of[id] ?? [];
  const stop = async () => {
    if (!(await confirmAction(`Cancel every run of ${id} that isn't over? Those that wait, too. What they did stays done, and the rest never happens.`, { action: "Cancel them all", keep: "Go back" }))) return;
    const done = await act(id, "They weren't canceled", () => call<{ canceled: number }>("POST", `${base}/functions/${encodeURIComponent(id)}/cancel`));
    if (!done) return;
    void latest.again();
    showNotice({ text: done.got.canceled ? `${done.got.canceled} ${done.got.canceled === 1 ? "run" : "runs"} canceled` : "None was running or waiting" });
  };
  return (
    <Beside
      title={id}
      close={() => go({ item: null })}
      actions={
        f &&
        can.change && (
          <Button onClick={() => begin({ ...blank, fn: id })}>
            <Play />
            Run
          </Button>
        )
      }
    >
      <div className="tk-one">
        {!f ? (
          <p className="tk-quiet">No app has this function any more. Its runs are still in Runs.</p>
        ) : (
          <>
            {f.last?.status === "failed" && (
              <p className="tk-said">
                <i data-is="failed" />
                <strong data-bad="">{stopOf(f.last.stopped, false, false)}</strong>
                <To className="rp-place" change={{ place: "runs", item: f.last.id }}>
                  See the run
                </To>
              </p>
            )}
            {runs.length > 0 && (
              <div className="tk-lately">
                <Strip runs={runs} />
                <To className="rp-place" change={{ place: "runs", of: id }}>
                  Its runs
                </To>
              </div>
            )}
            <dl className="tk-facts">
              <Fact name="Starts">{startOf(f)}</Fact>
              <Fact name="App">{f.app_id}</Fact>
              {f.url && <Fact name="Address">{f.url.replace(/^https?:\/\//, "")}</Fact>}
              {off && <Fact name="Paused">{(off === "queue" ? onlyQueue : meanwhile) + limited(f)}</Fact>}
            </dl>
            <div>
              <h3>What its code says</h3>
              <ul className="tk-rules">
                {rulesOf(f).map((r) => (
                  <li key={r}>{r}</li>
                ))}
              </ul>
            </div>
            {can.change && (
              <div className="tk-decide tk-row">
                <Button disabled={busy === id || busy === `fn:${id}`} onClick={() => toggle(f)}>
                  {off ? <Play /> : <Pause />}
                  {off ? "Resume" : "Pause"}
                </Button>
                {can.manage && (
                  <Button data-danger="" disabled={busy === id} onClick={() => void stop()}>
                    <Ban />
                    Cancel its runs
                  </Button>
                )}
              </div>
            )}
            {can.change && !can.manage && (
              <p className="tk-quiet">
                Only admins can stop all its runs at once. You can cancel each one in <To change={{ place: "runs", of: id, item: null }}>Runs</To>. <AskAdmins />
              </p>
            )}
          </>
        )}
      </div>
    </Beside>
  );
}
