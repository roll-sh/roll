import { expect, it } from "vitest";
import type { AppEvent, Domain, LogLine, OpenAlert, Service } from "@/lib/apps-api";
import type { Deploy, Env } from "./data";
import { recordsOf, toDo } from "./domain-records";
import { entriesOf, withEnds } from "./log-model";
import { aheadOf, causeOf, changedOf, liveRun, needsOf, runs, titleOf, usual, wayBack } from "./model";
import { asName, runsOf, type Column, type Var, type Vars } from "./vars";

const dep = (id: string, more: Partial<Deploy> = {}) => ({ id, environment: "production", status: "inactive", trigger: "push", message: `Change ${id}`, created_at: 0, finished_at: 1, ready_ms: 20_000, ...more }) as Deploy;
const env = (more: Partial<Env> = {}) => ({ name: "production", state: "running", ephemeral: false, instances: [], domains: [], active: null, crash_loop: null, ...more }) as unknown as Env;
const event = (kind: string, data: Record<string, unknown>, deployment: string | null = null) => ({ seq: 1, at: 1_000, kind, service: "svc_1", environment: "production", deployment, data }) as AppEvent;

it("asks for one deploy where the project's secrets don't get here yet, and leaves what only wants to be known to Variables", () => {
  const say = (why: string) =>
    needsOf({
      service: { id: "svc_1", run: { type: "web" }, source: { kind: "upload" } } as Service,
      env: env({ active: { id: "dep_1" } as Env["active"], notices: [`none of the project's production secrets reach this service: ${why}`, "DATABASE_URL comes from the project's secrets, not from the linked database main"] }),
      deploys: [dep("dep_1", { status: "active" })],
      events: [],
      alerts: [],
      now: 2_000,
      time: String,
    });
  const before = say("roll hasn't recorded that the service belongs to this project. Deploy it once and they do");
  expect(before).toEqual([expect.objectContaining({ id: "withheld", bad: false, buttons: [expect.objectContaining({ do: "again" })] })]);
  const other = say("roll has the service down as another project's. Ask whoever runs this roll to put it right");
  expect(other).toEqual([expect.objectContaining({ id: "withheld", bad: true, text: "roll has the service down as another project's. Ask whoever runs this roll to put it right.", buttons: [] })]);
});

it("says why a crashed service is down, with its last lines and the version to go back to", () => {
  const deploys = [dep("dep_3", { status: "active" }), dep("dep_2", { status: "failed", ready_ms: null }), dep("dep_1")];
  const [need] = needsOf({
    service: { id: "svc_1", run: { type: "web" }, source: { kind: "repo" } } as Service,
    env: env({ state: "crashed", active: { id: "dep_3" } as Env["active"] }),
    deploys,
    events: [event("instance.crashed", { reason: "it ran out of memory", instance: "ins_1" }, "dep_3")],
    alerts: [],
    now: 2_000,
    time: String,
  });
  expect(need).toMatchObject({ bad: true, title: "It ran out of memory" });
  expect(need.buttons).toContainEqual(expect.objectContaining({ do: "logs", deploy: "dep_3", instance: "ins_1", end: 1_000 }));
  expect(need.buttons).toContainEqual(expect.objectContaining({ do: "back", to: "dep_1" }));
  // No alert came with it, so there's nothing to take.
  expect(need.alert).toBeUndefined();
});

it("offers what takes a problem's cause back, and nothing where nobody knows it", () => {
  const H = 3_600_000;
  const at = 100 * H;
  const went = (id: string, ago: number, more: Partial<Deploy> = {}) => dep(id, { created_at: at - ago - 60_000, finished_at: at - ago, ...more });
  const set = (ago: number, key: string, before: unknown, after: unknown, environment = "production") => ({ ...event(environment ? "audit.environment" : "audit.settings", { changes: [{ key, before, after }] }), environment, at: at - ago }) as AppEvent;
  const why = (kind: string, deploys: Deploy[], events: AppEvent[] = [], own = {}) => causeOf({ kind, environment: "production", opened_at: at }, deploys, events, own);
  const old = went("dep_1", 50 * H);
  const smaller = [went("dep_2", 0.1 * H, { status: "active", trigger: "settings" }), old];
  // It went live with less.
  const less = set(0.2 * H, "run.memory_mb", 1024, 512);
  expect(why("alert.memory", smaller, [less])).toEqual({ after: "6m after its memory went from 1 GB to 512 MB", fix: { do: "size", field: "memory_mb", from: 512, to: 1024, name: "Back to 1 GB", main: true } });
  expect(why("alert.memory", smaller, [{ ...less, kind: "audit.settings", environment: "" }]).fix?.name).toBe("Back to 1 GB");
  // The service's own size isn't what this environment runs with.
  expect(why("alert.memory", smaller, [{ ...less, kind: "audit.settings", environment: "" }], { memory_mb: 512 }).fix?.name).toBe("Roll back");
  expect(why("alert.cpu", smaller, [less]).fix?.name).toBe("Roll back");
  // Set, and still waiting for a deploy: it runs with what it had.
  expect(why("alert.memory", [went("dep_2", 20 * H, { status: "active" }), old], [less]).fix?.name).toBe("Give it more memory");
  // New code, a moment ago or long ago.
  const fresh = [went("dep_2", 2 * H, { status: "active" }), old];
  expect(why("alert.errors", fresh)).toEqual({ after: "2h after the last deploy", fix: { do: "back", to: "dep_1", name: "Roll back", main: true } });
  expect(why("alert.errors", [went("dep_2", 20 * H, { status: "active" }), old])).toEqual({});
  // Something else was changed since, and works at once.
  expect(why("alert.errors", fresh, [set(0.1 * H, "rate_limit.per_minute", null, 60)])).toEqual({ after: "6m after a change in its settings: limit for each visitor" });
  // Another version went live since, and it's still wrong.
  expect(why("alert.errors", [went("dep_3", -1 * H, { status: "active" }), ...fresh.map((d) => ({ ...d, status: "inactive" as const }))])).toEqual({});
});

it("counts how far another environment is ahead, and says nothing where that can't be told", () => {
  const there = [dep("s_5", { status: "active", trigger: "settings", revision: "c", message: "Redeploy: 1 GB" }), dep("s_4", { trigger: "manual", revision: "c", message: "Redeploy of s_3" }), dep("s_3", { revision: "c" }), dep("s_x", { status: "failed", ready_ms: null, revision: "x" }), dep("s_2", { revision: "b" }), dep("s_1", { revision: "a" })];
  const ids = (there: readonly Deploy[], more: Partial<Deploy>) => aheadOf(there, [dep("p_1", { status: "active", ...more })]).map((d) => d.id);
  const here = (more: Partial<Deploy>) => ids(there, more);
  // A commit counts once and is named by itself. One that failed goes along with the next.
  expect(here({ trigger: "promote", rollback_of: "s_1", revision: null })).toEqual(["s_3", "s_x", "s_2"]);
  expect(ids(there.filter((d) => d.id !== "s_x"), { revision: "b" })).toEqual(["s_3"]);
  // Only its settings differ.
  expect(here({ revision: "c" })).toEqual([]);
  expect(here({ revision: "other" })).toEqual([]);
  // Somebody went back there, to before what runs here.
  expect(aheadOf([dep("s_5", { status: "active", trigger: "rollback", rollback_of: "s_1", revision: "a" }), ...there.map((d) => ({ ...d, status: "inactive" as const }))], [dep("p_1", { status: "active", revision: "b" })])).toEqual([]);
});

it("tells which DNS record is missing or wrong out of the server's one sentence", () => {
  // As `domain_diagnosis` (crates/apps-control/src/model.rs) writes them.
  const at = (error: string | null) => recordsOf({ hostname: "api.acme.example", kind: "custom", status: "pending", record: "both", target: "up.roll.site", token: "rlv_1", error } as unknown as Domain);
  const states = (error: string) => at(error).records.map((r) => [r.type, r.state]);
  const txt = "no TXT _roll-challenge.api.acme.example with the token yet";
  expect(states(`${txt}; and api.acme.example points at shops.oldhost.example instead of up.roll.site`)).toEqual([["CNAME", "wrong"], ["TXT", "missing"]]);
  expect(toDo(at(`${txt}; and api.acme.example points at shops.oldhost.example instead of up.roll.site`).records)).toBe("change the CNAME and add the TXT");
  expect(states(`${txt} (the CNAME to up.roll.site routes it; the TXT record proves it's yours)`)).toEqual([["CNAME", "found"], ["TXT", "missing"]]);
  expect(states("the TXT _roll-challenge.api.acme.example holds something else (rlv_9)")).toEqual([["CNAME", "found"], ["TXT", "wrong"]]);
  expect(at("something new").rest).toBe("something new");
  expect(at(null).records).toEqual([
    { type: "CNAME", name: "api.acme.example", value: "up.roll.site" },
    { type: "TXT", name: "_roll-challenge.api.acme.example", value: "rlv_1" },
  ]);
  // The top of a domain: its certificate's provider wants a TXT record of its own, also once roll knows whose it is.
  const top = (status: string, error: string | null, tls: string) =>
    recordsOf({ hostname: "acme.example", kind: "custom", status, record: "both", target: "up.roll.site", token: "rlv_1", error, tls, tls_error: tls === "pending" ? "no TXT _cf-custom-hostname.acme.example with 7a88-1 seen yet: acme.example can't have a CNAME, so its certificate needs this record too" : null } as unknown as Domain).records;
  expect(top("pending", null, "pending").map((r) => r.name)).toEqual(["acme.example", "_roll-challenge.acme.example", "_cf-custom-hostname.acme.example"]);
  expect(toDo(top("pending", "no TXT _roll-challenge.acme.example with the token yet; and acme.example has no CNAME to up.roll.site yet", "pending"))).toBe("add the ALIAS and both TXT records");
  expect(top("active", null, "pending").map((r) => r.state)).toEqual(["found", "found", "missing"]);
  expect(top("active", null, "issued").map((r) => r.state)).toEqual(["found", "found"]);
  // Proved by the TXT alone, the CNAME not there yet.
  const late = recordsOf({ hostname: "api.acme.example", kind: "custom", status: "active", record: "both", target: "up.roll.site", token: "rlv_1", error: null, tls: "pending", tls_error: "api.acme.example has no CNAME to up.roll.site yet (a new record can take a few minutes to show)" } as unknown as Domain);
  expect(late.records.map((r) => r.state)).toEqual(["missing", "found"]);
});

it("goes further back after a rollback, and calls it what it went back to", () => {
  const back = dep("dep_4", { status: "active", trigger: "rollback", rollback_of: "dep_2", message: "Roll back to dep_2" });
  const all = [back, dep("dep_3"), dep("dep_2"), dep("dep_1")];
  expect(titleOf(back, all)).toEqual({ title: "Change dep_2", how: "back" });
  expect(wayBack(all, "dep_4", new Set())?.id).toBe("dep_1");
  expect(wayBack(all, "dep_4", new Set(["dep_1"]))).toBeUndefined();
});

it("offers no way back to the version somebody went back to already, and still one to it with other settings", () => {
  const all = [dep("dep_5", { status: "active", trigger: "rollback", rollback_of: "dep_1" }), dep("dep_4"), dep("dep_3", { trigger: "rollback", rollback_of: "dep_1" }), dep("dep_2", { trigger: "settings", message: "Redeploy of dep_1" }), dep("dep_1")];
  expect(all.filter((d) => runs(all, "dep_5", d)).map((d) => d.id)).toEqual(["dep_5", "dep_3", "dep_1"]);
});

it("says how long one usually takes by the ones like it: a rollback has no build", () => {
  const took = (id: string, ms: number, more: Partial<Deploy> = {}) => dep(id, { created_at: 1_000, finished_at: 1_000 + ms, ...more });
  const back = took("dep_9", 3_000, { trigger: "rollback" });
  const all = [back, took("dep_3", 41_000), took("dep_2", 40_000), took("dep_1", 42_000)];
  expect(usual(all, dep("dep_10", { trigger: "push" }))).toBe(41_000);
  expect(usual(all, dep("dep_10", { trigger: "rollback" }))).toBe(3_000);
  expect(usual(all.slice(1), dep("dep_10", { trigger: "promote" }))).toBeNull();
});

it("names the keys the last deploy failed without, as its card does, and leads to where they're set", () => {
  const say = (unset: string[], error: string | null = null) => needsOf({ service: { id: "svc_1", run: { type: "web" }, source: { kind: "repo" } } as Service, env: env({ active: { id: "dep_1" } as Env["active"] }), deploys: [dep("dep_2", { status: "failed", error, ready_ms: null }), dep("dep_1", { status: "active" })], events: [], alerts: [], unset, now: 2_000, time: String })[0];
  expect(say(["STRIPE_KEY", "MAIL_KEY"]).title).toBe("2 keys aren't set: STRIPE_KEY, MAIL_KEY");
  expect(say(["STRIPE_KEY"])).toMatchObject({ title: "STRIPE_KEY isn't set", buttons: [{ name: "See why" }, { do: "place", place: "variables", name: "Set it" }] });
  expect(say([]).title).toBe("The last deploy failed");
  // A link stopped it: the words are its cause's, and the button goes where it's unlinked.
  expect(say([], "the variables of the link to redis cache are left out: it points to something that's gone. Nothing was put live, and what's live now stays as it is")).toMatchObject({
    text: "Something it uses isn't in this project any more. Unlink it under Variables, or bring it back. The one before it still answers.",
    buttons: [{ name: "See why" }, { do: "place", place: "variables", name: "Show it" }],
  });
});

it("names a changed setting the same whether the server says its group or not", () => {
  for (const key of ["memory_mb", "run.memory_mb"]) expect(changedOf(event("audit.settings", { changes: [{ key, before: 512, after: 1024 }] }))).toBe("changed Memory from 512 MB to 1 GB");
  expect(changedOf(event("audit.environment", { changes: [{ key: "rate_limit.per_minute", before: null, after: 60 }] }))).toBe("changed Rate limit per minute from none to 60");
});

it("keeps a stack trace under its line, and the end after the last thing a process said", () => {
  const line = (t: number, text: string, trace?: "start" | "more") => ({ t, text, trace, stream: "stderr", instance: "ins_1", deployment: "dep_1" }) as LogLine;
  const all = withEnds(entriesOf([line(1, "listening"), line(2, "TypeError", "start"), line(3, "  at pay", "more"), line(4, "bye")]), [{ at: 3, reason: "It exited with code 1", instance: "ins_1", deployment: "dep_1" }]);
  expect(all.map((e) => [e.line.text, e.more.length])).toEqual([
    ["The process exited with code 1", 0],
    ["bye", 0],
    ["TypeError", 1],
    ["listening", 0],
  ]);
});

it("says a variable is the same in two environments only when the server compared it", () => {
  const columns = [{ slug: "staging" }, { slug: "production" }] as Column[];
  const cell = { name: "KEY", masked: "••••••••", source: "service" as const };
  const of = (differ: string[] | null) => ({ columns, differ: { value: [differ] } }) as unknown as Vars;
  const v = (more = {}): Var => ({ name: "KEY", from: "own", cells: { staging: { ...cell, ...more }, production: { ...cell, ...more } } });
  expect(runsOf(v(), of([]))).toHaveLength(1);
  expect(runsOf(v(), of(["KEY"]))).toHaveLength(2);
  expect(runsOf(v(), of(null))).toHaveLength(2);
  expect(runsOf(v({ sealed: true }), of([]))).toHaveLength(2);
});

it("makes a typed name one a shell takes", () => {
  expect(["stripe key", "STRIPE_KEY", "3d-secure", "lower_case"].map(asName)).toEqual(["STRIPE_KEY", "STRIPE_KEY", "_3D_SECURE", "lower_case"]);
});

it("says what waits for a deploy by what people will notice, and builds the live commit again when the build changed", () => {
  const live = dep("dep_1", { status: "active", revision: "abc", created_at: 500 });
  const service = { id: "svc_1", run: { type: "web", port: 9090, cpu: 2, memory_mb: 512 }, source: { kind: "repo" } } as unknown as Service;
  const pending = { variables: { added: [], removed: [], changed: ["LOG_LEVEL"] }, run: ["cpu", "port"], secrets: false };
  const set = (changes: object[], at = 1_000) => ({ ...event("audit.settings", { changes }), environment: "", at }) as AppEvent;
  const at = (events: AppEvent[]) => ({ service, env: env({ needs_deploy: true, active: { id: "dep_1" } as Env["active"] }), deploys: [live], events, alerts: [], pending, now: 2_000, time: String });
  const size = set([{ key: "run.cpu", before: 1, after: 2 }]);
  const waits = (events: AppEvent[]) => needsOf(at(events)).find((n) => n.id === "waits")!;
  expect(waits([size])).toMatchObject({ title: "3 changes wait for a deploy", text: "Visitors go to port 9090. LOG_LEVEL and CPU to 2.", felt: true, buttons: [{ do: "again" }] });
  // Until then it runs as it did.
  expect(liveRun(at([size]), 500)).toMatchObject({ cpu: 1, memory_mb: 512 });
  // A server that says what runs now is believed over the log, and settings alone can be put back.
  const said = (run: object, was: object, over: object = {}, of = "production") => {
    const all = { ...at([]), pending: { variables: null, run: Object.keys(was), was: was as Record<string, unknown> }, env: { ...at([]).env, name: of, run } as Env, ...over };
    return { ...needsOf(all).find((n) => n.id === "waits")!, runs: liveRun(all, 500) };
  };
  expect(said({}, { memory_mb: 1024, cpu: 1 })).toMatchObject({ text: "Memory from 1 GB to 512 MB and CPU from 1 to 2.", runs: { cpu: 1, memory_mb: 1024 }, buttons: [{ do: "again" }, { do: "put", own: false, run: { memory_mb: 1024, cpu: 1 }, name: "Put them back" }] });
  expect(said({ cpu: 4 }, { cpu: 2 }, {}, "staging").buttons[1]).toMatchObject({ do: "put", own: true, run: { cpu: null } });
  // Not where it's the service's for another environment too, some of it isn't a setting, or a build may have worked it out.
  expect(said({}, { cpu: 1 }, {}, "staging").buttons).toHaveLength(1);
  expect(said({}, { cpu: 1 }, { pending: { variables: { added: ["A"], removed: [], changed: [] }, run: ["cpu"], was: { cpu: 1 } } }).buttons).toHaveLength(1);
  expect(said({}, { port: 3000 }).buttons).toHaveLength(1);
  const build = set([{ key: "build.install", before: null, after: "npm ci" }]);
  expect(waits([size, build]).buttons).toMatchObject([{ do: "rebuild", revision: "abc" }]);
  // Put back, there's nothing to build.
  expect(waits([build, set([{ key: "build.install", before: "npm ci", after: null }], 1_100)]).buttons).toMatchObject([{ do: "again" }]);
});

it("says who has been in an app that could sleep for over an hour, and nothing where an end can be lost", () => {
  const hours = (n: number) => n * 3_600_000;
  const opened = (at: number, data: Record<string, unknown>, kind = "audit.exec.opened") => ({ ...event(kind, { actor: "usr_ada", ...data }), at });
  const say = (events: AppEvent[], min_instances = 0) =>
    needsOf({ service: { id: "svc_1", run: { type: "web", min_instances }, source: { kind: "repo" } } as Service, env: env(), deploys: [], events, alerts: [], now: hours(4), time: String, named: () => "Ada" });
  expect(say([opened(hours(1), { shell: "shl_1" })])).toEqual([expect.objectContaining({ id: "shell", title: "Ada has been in it for 3h", buttons: [expect.objectContaining({ place: "shell" })] })]);
  expect(say([opened(hours(1), { shell: "shl_1" }), event("audit.exec.session", { shell: "shl_1", why: "left" })])).toEqual([]);
  expect(say([opened(hours(3.5), { shell: "shl_1" }), opened(hours(1), {})])).toEqual([]);
  // It never sleeps anyway, so only a copy costs more.
  expect(say([opened(hours(1), { shell: "shl_1" })], 1)).toEqual([]);
  expect(say([opened(hours(1), { shell: "shl_2" }, "audit.console.opened")], 1)).toHaveLength(1);
});

it("says why a preview has no data yet, with the button that runs its command again", () => {
  const say = (more: Partial<Env>) => needsOf({ service: { id: "svc_1", run: { type: "web" }, source: { kind: "repo" } } as Service, env: env({ name: "pv-42", ephemeral: true, ...more }), deploys: [], events: [], alerts: [], now: 2_000, time: String });
  expect(say({ preview_seed: { status: "succeeded" } })).toEqual([]);
  const [failed] = say({ preview_seed: { status: "failed", job: "job_1", error: "failed (exit 1)" } });
  expect(failed).toMatchObject({ bad: true, text: "The command that fills it in ended with exit 1." });
  expect(failed.buttons).toEqual([expect.objectContaining({ do: "place", place: "jobs", item: "job_1" }), expect.objectContaining({ do: "seed" })]);
  // Without its database there's nothing to fill: only that is said.
  const left = say({ preview_seed: { status: "skipped", error: "a linked database was left out" }, left_out: "it has no MYSQL_ROOT_PASSWORD (a database never runs without its passwords): set it in the environment's variables" });
  expect(left).toEqual([expect.objectContaining({ id: "left", title: "MYSQL_ROOT_PASSWORD isn't set", buttons: [expect.objectContaining({ place: "variables" })] })]);
});

it("tells a schedule that keeps failing once, with the alert it opened, and leads to its runs", () => {
  const H = 3_600_000, now = Date.UTC(2026, 11, 24, 12);
  const alert = { id: "alr_1", service: "svc_1", environment: "production", kind: "cron.failed", about: "api in production: schedule digests failed", opened_at: now - 30 * H } as OpenAlert;
  const digests = { name: "digests", schedule: "0 7 * * *", next_run_at: now + 19 * H, last: { job: "job_1", status: "failed", started_at: now - 5 * H }, failing_since: now - 30 * H };
  const all = needsOf({ service: { id: "svc_1", name: "api", run: { type: "web" }, source: { kind: "repo" } } as Service, env: env({ active: { id: "dep_1" } as Env["active"], schedules: [digests] as Env["schedules"] }), deploys: [dep("dep_1", { status: "active" })], events: [], alerts: [alert], now, time: String });
  expect(all).toEqual([expect.objectContaining({ title: "digests keeps failing", alert, buttons: [expect.objectContaining({ place: "jobs", item: "digests" })] })]);
});
