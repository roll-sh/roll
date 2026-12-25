import { expect, it } from "vitest";
import type { AppEvent, OpenAlert } from "@/lib/apps-api";
import { ofAudit } from "./did";
import { pastOf, problemsOf, storyOf, takersOf, wasOf, wrongOf } from "./problem";

const MIN = 60_000;
const start = 1_800_000_000_000;
const alert = (id: string, at: number, by?: string, environment = "production"): OpenAlert => ({ id, seq: 1, kind: "check.down", service: "svc_api", environment, about: "", opened_at: at, acked: by ? { by, at: at + MIN } : null, escalated_at: null });
const did = (at: number, kind = "environment", environment = "production") => ofAudit({ seq: at, at, kind: "audit." + kind, service: "svc_api", environment, deployment: null, data: { actor: "usr_1" } } as AppEvent);

it("says how long after the last change a problem began, and leaves out what changed nothing or happened elsewhere", () => {
  const told = storyOf([did(start - 5 * MIN), did(start - 2 * MIN, "variables.revealed"), did(start - MIN, "environment", "staging"), did(start - 30 * 60 * MIN), did(start + 9 * MIN)], [alert("a", start, "usr_2")]);
  expect(told.map((t) => ("began" in t ? `began ${t.later! / MIN} later` : "took" in t ? `${t.took} took it` : (t.at - start) / MIN))).toEqual([-5, "began 5 later", "usr_2 took it", 9]);
});

it("is nobody's while a part of it is nobody's", () => {
  const all = [alert("a", start, "usr_2"), alert("b", start + MIN)];
  expect(takersOf(all)).toEqual([]);
  expect(takersOf([all[0]])).toEqual(["usr_2"]);
  expect(problemsOf([alert("s", start - MIN, undefined, "staging"), ...all]).get("service:svc_api")!.map((a) => a.id)).toEqual(["a", "b", "s"]);
});

it("says a crash loop has gone quiet only once it has", () => {
  const loop = (quiet: number) => wrongOf({ ...alert("c", Date.now() - 60 * MIN), kind: "crash_loop", last_at: Date.now() - quiet * MIN }, "api");
  expect(loop(9)).toBe("Keeps crashing");
  expect(loop(11)).toMatch(/^Crashed .+ to /);
});

it("says what's over in the past and for how long, and what isn't over as it is", () => {
  const was = (kind: string, about: string, lasted?: number) => wasOf({ ...alert("a", Date.now() - 50 * MIN), kind, about: `api in production: ${about}`, closed_at: lasted && Date.now() - 50 * MIN + lasted * MIN });
  expect(was("check.down", "/health is down", 12)).toBe("/health was down, for 12 minutes");
  expect(was("alert.errors", "errors", 1)).toBe("Too many requests failed, for 1 minute");
  expect(was("deploy.failed", "deploy failed", 40)).toBe("A deploy failed, put right after 40 minutes");
  expect(was("alert.errors", "errors")).toBe("Too many requests fail, for 50 minutes now");
  expect(pastOf({ ...alert("a", start), kind: "alert.errors" }, "api")).toBe("Too many requests failed");
});
