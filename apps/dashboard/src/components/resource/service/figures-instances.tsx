import { RotateCw } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi } from "@/lib/apps-api";
import { showNotice } from "@/lib/notice";
import { as, sizeOf } from "../chart";
import { Button, Say } from "../states";
import type { Desk } from "./desk";
import { FAILS, instanceName, oddOne, share, time } from "./figures";
import { Answer, Spark } from "./figures-parts";
import type { Figures } from "./figures-read";
import { startsWithout } from "./links";
import { titleOf } from "./model";
import { useNow } from "./parts";
import { memory, span } from "./words";

const cores = (v: number) => (v < 1 ? v.toFixed(2) : v.toFixed(1)).replace(/\.?0+$/, "") || "0";

/** Which instance: what each of them uses and how it answers, with the way to have a fresh one instead. */
export function Instances({ desk, figures }: { desk: Desk; figures: Figures }) {
  const { app, rights, go } = desk;
  const env = app.env.value!;
  const deploys = app.deploys.value ?? [];
  const now = useNow(30_000);
  const run = figures.run!;
  const split = figures.routes.value?.instances;
  const used = figures.metrics.value?.by_instance;
  const all = env.instances.filter((i) => i.state !== "stopped" && i.state !== "suspended");
  if (!all.length) {
    const asleep = env.state === "stopped" || env.state === "suspended";
    const down = !env.paused && !asleep;
    return <Say title={env.paused ? "Nothing runs while it's paused" : asleep ? "It's asleep" : "Nothing is running"} action={down && <Button onClick={() => go({ place: "logs" })}>See its logs</Button>}>{env.paused ? "Resume it, and its instances are here." : asleep ? (figures.http ? "It wakes with the next request, and its instances are here then." : "Its instances are here when it runs.") : "An instance is here from the moment it starts."}</Say>;
  }
  const odd = oddOne((split ?? []).filter((s) => all.some((i) => i.id === s.instance)));
  const several = new Set(all.map((i) => i.deployment)).size > 1;
  const said = odd
    ? { title: `${instanceName(odd.it.instance!)} is ${odd.fails ? "failing" : "slower than the rest"}`, text: odd.why, bad: odd.fails }
    : { title: all.length === 1 ? "One instance is running" : `${all.length} instances are running`, text: all.length > 1 && figures.http && split?.length ? "They answer about as fast as each other." : undefined };
  /** The server starts a fresh one first where two may run at once (crates/apps-control/src/live.rs, restart_instance). */
  const first = (i: (typeof all)[number]) => run.type === "web" && !run.volume && run.rollout?.overlap !== false && i.deployment === env.active?.id && !env.canary && all.length < Math.max(1, run.max_instances);
  const restart = async (it: (typeof all)[number]) => {
    const { id } = it;
    const alone = all.length === 1 && !first(it) ? ` It's the only one, so ${run.type === "web" ? "nobody gets an answer" : "nothing is worked on"} until the fresh one is up.` : "";
    const without = await startsWithout(app.id, env);
    if ((alone || without) && !(await confirmAction(`Restart it?${alone}${without}`, { action: "Restart" }))) return;
    const done = await app.act("restart:" + id, "Couldn't restart it", () => appsApi.restartInstance(app.id, app.name, id));
    if (done) showNotice({ text: "A fresh one is in its place" });
  };
  return (
    <>
      <Answer said={said} />
      <ul className="an-instances">
        {all.map((i) => {
          const s = split?.find((x) => x.instance === i.id);
          const u = used?.find((x) => x.instance === i.id);
          const d = deploys.find((x) => x.id === i.deployment);
          const [cpu, ram] = [u?.cpu.at(-1), u?.memory_bytes.at(-1)];
          const limit = run.memory_mb * 1024 ** 2;
          const failed = s && (s.errors / (s.requests || 1)) * 100;
          return (
            <li key={i.id} data-odd={i.id === odd?.it.instance || undefined}>
              <header>
                <div>
                  <h3>{instanceName(i.id)}</h3>
                  <p>
                    {i.state !== "running" ? "Starting" : i.started_at ? `Up for ${span(now - i.started_at)}` : "Running"}
                    {several && d && `, ${titleOf(d, deploys).title}`}
                  </p>
                </div>
                <button type="button" className="an-link" onClick={() => go({ place: "logs", instance: i.id })}>
                  Logs
                </button>
                {rights.deploy && i.state === "running" && (
                  <Button disabled={!!app.acting} title={first(i) ? "A fresh one answers before this one stops" : undefined} onClick={() => void restart(i)}>
                    <RotateCw data-turning={app.acting === "restart:" + i.id || undefined} />
                    {app.acting === "restart:" + i.id ? "Starting a fresh one…" : "Restart"}
                  </Button>
                )}
              </header>
              <div className="an-uses">
                <figure data-hot={(cpu !== undefined && cpu >= run.cpu * 0.9) || undefined}>
                  <figcaption>
                    CPU <b>{cpu === undefined ? "Not measured" : cores(cpu)}</b>
                    {cpu !== undefined && <small> / {cores(run.cpu)}</small>}
                  </figcaption>
                  {u && u.cpu.length > 1 && <Spark values={u.cpu} top={run.cpu} label="CPU in the last hour" />}
                </figure>
                <figure data-hot={(ram !== undefined && ram >= limit * 0.9) || undefined}>
                  <figcaption>
                    Memory <b>{ram === undefined ? "Not measured" : sizeOf(ram, limit)[0]}</b>
                    {ram !== undefined && <small> / {memory(run.memory_mb)}</small>}
                  </figcaption>
                  {u && u.memory_bytes.length > 1 && <Spark values={u.memory_bytes} top={limit} label="Memory in the last hour" />}
                </figure>
                {figures.http && (
                  <dl>
                    <div data-hot={(odd?.it === s && !!s && !odd!.fails) || undefined}>
                      <dt title="19 in 20 are faster than this">p95</dt>
                      <dd>{s ? time(s.p95_ms) : "–"}</dd>
                    </div>
                    <div data-hot={(failed !== undefined && failed >= FAILS) || undefined}>
                      <dt>Failed</dt>
                      <dd>{s ? share(s.errors, s.requests) : "–"}</dd>
                    </div>
                    <div>
                      <dt>Requests</dt>
                      <dd>{s ? as.count.read(s.requests)[0] : "–"}</dd>
                    </div>
                  </dl>
                )}
              </div>
            </li>
          );
        })}
      </ul>
    </>
  );
}
