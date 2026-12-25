import { useState } from "react";
import type { Service } from "@/lib/apps-api";
import { env as envPath, PRODUCTION, svc } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { call, callQuiet } from "@/lib/roll-api";
import { canDo, workspaceApi, type ProjectCan } from "@/lib/workspace-api";
import { useOpenCard, type User } from "../open";
import { Quiet, useDo } from "../stream/parts";
import { AppLink } from "../used-by";
import { listOf } from "./words";

/** How an app stands that could read a queue, and what gets it going. Null: it runs, or nobody can say. */
export function idle(s: Pick<Service, "run" | "environments"> | null, environment: string): { says: string; does?: "wake" | "resume" } | null {
  const e = s?.environments.find((e) => e.name === environment);
  if (!s || !e) return null;
  if (e.attention?.includes("paused")) return { says: "Paused", does: "resume" };
  if (e.state === "crashed") return { says: "Down" };
  if (e.state === "none") return { says: "Not deployed" };
  // One that runs by its schedule rests in between.
  return s.run.type !== "cron" && (e.state === "stopped" || e.state === "suspended") ? { says: "Asleep", does: "wake" } : null;
}

type Reads = User & { service: Service | null };
/** Nobody reads the queue. Which app should is only in that app's code: said, and beside it the apps on this host that don't run. */
export function NoReader() {
  const { usedBy, project } = useOpenCard();
  const heard = useKnown<Reads[]>(usedBy.length ? `idle?${usedBy.map((u) => u.id).join()}` : null, {
    every: 10_000,
    read: () => Promise.all(usedBy.map(async (u) => ({ ...u, service: await callQuiet<Service>(svc(u.id)).catch(() => null) }))),
  });
  const can = useKnown<ProjectCan>(project.id ? `/v1/workspace/projects/${encodeURIComponent(project.id)}/can` : null, { every: 60_000, read: () => workspaceApi.can(project.id) });
  const { wrong, run } = useDo();
  const [going, go] = useState<readonly string[]>([]);
  if (usedBy.length && !heard.value && !heard.error) return null;
  const still = (heard.value ?? []).flatMap((u) => {
    const how = idle(u.service, u.environment);
    return how ? [{ ...u, how }] : [];
  });
  const start = (u: User, does: "wake" | "resume") =>
    run(u.id, `${u.name} wasn't started`, async () => {
      go((all) => [...all, u.id]);
      try {
        if (does === "wake") await call("POST", `${envPath(u.id, u.environment)}/wake`);
        else await call("PUT", envPath(u.id, u.environment), { paused: false });
        await heard.again();
      } finally {
        go((all) => all.filter((id) => id !== u.id));
      }
    });
  const names = listOf(usedBy.map((u) => u.name), 3);
  return (
    <>
      <Quiet>
        roll doesn&apos;t know which app reads it.{" "}
        {still.length ? `${still.length === 1 ? "This one uses" : "These use"} the host and ${still.length === 1 ? "isn't" : "aren't"} running:` : `Start that one, and it goes on with what waits.${usedBy.length && heard.value ? ` ${names} ${usedBy.length === 1 ? "uses" : "use"} this host and ${usedBy.length === 1 ? "is" : "are"} running.` : ""}`}
      </Quiet>
      {still.length > 0 && (
        <ul className="fl-lines">
          {still.map((u) => {
            const may = canDo(can.value, `service:${u.id}`, u.environment, u.how.does === "resume" && u.environment === PRODUCTION ? "deploy" : "write") === "yes";
            const does = may && u.how.does;
            return (
              <li key={u.id}>
                <div>
                  <strong>
                    <AppLink id={u.id} name={u.name} />
                  </strong>
                  <span>{u.how.says}</span>
                  {does && (
                    <button className="rp-place fl-off" disabled={going.includes(u.id)} onClick={() => void start(u, does)}>
                      {does === "wake" ? (going.includes(u.id) ? "Waking…" : "Wake it") : going.includes(u.id) ? "Resuming…" : "Resume it"}
                    </button>
                  )}
                </div>
              </li>
            );
          })}
        </ul>
      )}
      {wrong && <Quiet bad>{wrong}</Quiet>}
    </>
  );
}
