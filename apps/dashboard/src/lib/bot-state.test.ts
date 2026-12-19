import { describe, expect, it } from "vitest";
import { credential, liveOf, logOf, request, step, T0, turn } from "@/test/bots";
import { ackText, activityDays, activityStats, answersRequest, approvalOf, clock, decidedBy, displayState, duration, foldLine, mentions, platformWords, runsOn, stepLine, wordsAnswer } from "./bot-state";

describe("a session's display state (bots.md §2.3)", () => {
  it("is decided in order: a request, a hold, a tool running, a turn under way, a refusal by its reason, a failure, done", () => {
    const running = turn({ state: "running" });
    const cases: [string, Parameters<typeof displayState>[0], string][] = [
      ["an open request wins over a hold", { turns: [turn({ state: "held" })], requests: [request()] }, "needs_you"],
      ["a held turn", { turns: [turn({ state: "held" })], requests: [] }, "blocked"],
      ["a tool call running", { turns: [running], requests: [], live: liveOf(step({ status: "running" })) }, "working"],
      ["between tools", { turns: [running], requests: [], live: liveOf(step({ status: "done" })) }, "thinking"],
      ["nothing done yet", { turns: [turn({ state: "dispatching" })], requests: [] }, "thinking"],
      ["the thread's own request", { turns: [turn({ state: "waiting" })], requests: [] }, "needs_you"],
      ["the last turn failed", { turns: [turn({ state: "failed" })], requests: [] }, "failed"],
      ["the last turn was refused for no reason given", { turns: [turn({ seq: 1, state: "done" }), turn({ id: "btn_2", seq: 2, state: "refused" })], requests: [] }, "failed"],
      ["refused where nothing can fix it", { turns: [turn({ state: "refused", reason: "no_repo" })], requests: [] }, "failed"],
      ["refused for what a person can fix", { turns: [turn({ state: "refused", reason: "asker_no_plan" })], requests: [] }, "blocked"],
      ["refused at an emergency stop", { turns: [turn({ state: "refused", reason: "estop" })], requests: [] }, "blocked"],
      ["refused because a person said no", { turns: [turn({ state: "refused", reason: "declined" })], requests: [] }, "stopped"],
      ["refused because the bot is stopped", { turns: [turn({ state: "refused", reason: "bot_stopped" })], requests: [] }, "stopped"],
      ["the last turn was stopped", { turns: [turn({ state: "stopped" })], requests: [] }, "stopped"],
      ["a failure before a newer turn that finished", { turns: [turn({ seq: 1, state: "failed" }), turn({ id: "btn_2", seq: 2, state: "done" })], requests: [] }, "done"],
      ["an answered request", { turns: [turn({ state: "done" })], requests: [request({ state: "answered" })] }, "done"],
    ];
    for (const [what, s, want] of cases) expect(displayState(s), what).toBe(want);
  });

  it("reads steps of an older turn as no activity for the active one", () => {
    const s = { turns: [turn({ id: "btn_2", seq: 2, state: "running" })], requests: [], logs: [logOf([step({ status: "running" })], { turn: "btn_1" })] };
    expect(displayState(s)).toBe("thinking");
  });
});

describe("the runs on chip", () => {
  it("says which credential paid and where it ran, and why", () => {
    const mac = { kind: "machine" as const, id: "m_1", label: "@ana's Mac" };
    expect(runsOn(credential(), null)).toBe("runs on the org's pool");
    expect(runsOn(credential({ mode: "owner_plan", plan_of: "ana", label: "" }), mac)).toBe("runs on @ana's Claude plan · @ana's Mac");
    expect(runsOn(credential({ mode: "asker_plan", plan_of: "bo", provider: "codex" }), null)).toBe("runs on @bo's ChatGPT plan");
    expect(runsOn(credential({ mode: "endpoint", label: "the key 'acme-anthropic'", endpoint_id: "ep_1", decided_by: "pool.when_limited" }), null)).toBe("runs on key 'acme-anthropic' (the pool was limited)");
    expect(runsOn(null, null)).toBe("not started yet");

    expect(decidedBy("owner.default_credential", { handle: "rev", org: true }).why).toBe("The org's default for bots");
    expect(decidedBy("request:brq_9", { handle: "rev", org: true, requests: [request({ id: "brq_9", answered_by: "ana" })] }).why).toBe("@ana chose this for this turn");
  });
});

describe("steps", () => {
  it("say the present while running and the past once done, with counts and results", () => {
    expect(stepLine(step({ kind: "command", arg: "pnpm test", status: "running" }))).toEqual({ verb: "Running", arg: "pnpm test", code: true, result: null });
    expect(stepLine(step({ kind: "command", arg: "pnpm test", status: "failed", result: "2 failed" }))).toEqual({ verb: "Ran", arg: "pnpm test", code: true, result: "2 failed" });
    expect(stepLine(step({ kind: "read", count: 12 }))).toMatchObject({ verb: "Read", arg: "12 files", code: false });
    expect(stepLine(step({ kind: "push", arg: "bot/rev/a1b2", result: "2 commits" }))).toMatchObject({ verb: "Pushed to", arg: "bot/rev/a1b2", result: "2 commits" });
    // A tool's title that starts with the verb isn't said twice ("Read Read src/lib.rs").
    expect([stepLine(step({ kind: "read", arg: "Read src/lib.rs" })).arg, stepLine(step({ kind: "search", arg: 'Search "parse("' })).arg]).toEqual(["src/lib.rs", '"parse("']);
  });

  it("say roll's own tools by what they did, never by their names", () => {
    expect(stepLine(step({ kind: "roll", arg: "list_repos", status: "done" })).verb).toBe("Listed repos");
    expect(stepLine(step({ kind: "roll", arg: "list_changes in acme/web", status: "running" })).verb).toBe("Listing changes in acme/web");
    expect(stepLine(step({ kind: "roll", arg: "comment_work #12", status: "done" })).verb).toBe("Commented on issue #12");
    expect(stepLine(step({ kind: "roll", arg: "make_bot @ivy", status: "done" })).verb).toBe("Made a bot @ivy");
    expect(stepLine(step({ kind: "roll", arg: "mystery_thing", status: "done" })).verb).toBe("Used mystery thing");
  });

  it("fold a finished turn into its count and how long it took", () => {
    expect(foldLine(turn({ created_at: T0, started_at: T0 + 2, ended_at: T0 + 254 }), Array.from({ length: 12 }, () => ({ kind: "read" as const })))).toBe("12 steps · 4m 12s");
  });
});

describe("clocks", () => {
  it("count m:ss, then h:mm:ss, and say a duration in words", () => {
    expect([clock(5), clock(252), clock(3729)]).toEqual(["0:05", "4:12", "1:02:09"]);
    expect([duration(38), duration(252), duration(3840)]).toEqual(["38s", "4m 12s", "1h 4m"]);
  });
});

describe("the acknowledgement", () => {
  it("says it's asking a personal bot's person, waiting, or why it didn't run", () => {
    expect(ackText(null)).toBe("on it");
    expect(ackText({ display: "needs_you", turns: [turn({ state: "queued" })], requests: [request({ kind: "credential", for_user: "ana" })] })).toBe("asking @ana");
    expect(ackText({ display: "blocked", turns: [turn({ state: "held", reason_text: "Waiting for @ana's Mac to come online." })], requests: [] })).toBe("on hold: waiting for @ana's Mac to come online.");
    expect(ackText({ display: "failed", turns: [turn({ state: "refused", reason: "bot_stopped", reason_text: "Can't start: @rev is stopped." })], requests: [] })).toBe("didn't run: @rev is stopped.");
  });

  it("is answered by the person a request names, or any writer when it names none", () => {
    expect(answersRequest(request({ for_user: "Ada" }), { handle: "ada", writer: false })).toBe(true);
    expect(answersRequest(request({ for_user: "ada" }), { handle: "bo", writer: true })).toBe(false);
    expect(answersRequest(request({ for_user: null }), { handle: "bo", writer: true })).toBe(true);
    expect(answersRequest(request({ for_user: null, state: "answered" }), { handle: "bo", writer: true })).toBe(false);
  });
});

it("finds mentions outside code, quotes, links and email addresses", () => {
  const body = ["@rev can you look? cc @acme/lint", "`@notme` and ```\n@nor\n```", "> @quoted", "[@linked](https://x.y/@here) mail me@ada.dev", "@Rev again"].join("\n");
  expect(mentions(body)).toEqual(["rev", "acme/lint"]);
});

it("counts a bot's profile from its activity: pull requests opened, reviews and landings, by day", () => {
  const now = 200 * 86400 + 3600;
  const rows = [
    { session: "a", kind: "change" as const, at: now - 60 },
    { session: "a", kind: "landed" as const, at: now - 50 },
    { session: "b", kind: "review" as const, at: now - 86400 },
    { session: "c", kind: "landed" as const, at: now - 2 * 86400 },
    { session: "d", kind: "comment" as const, at: now - 3 * 86400 },
    { session: "e", kind: "review" as const, at: now - 40 * 86400 },
  ];
  expect(activityStats(rows, now)).toEqual({ sessions: 4, changes: 1, reviews: 1, landings: 2 });
  const days = activityDays(rows, now);
  expect(days).toHaveLength(365);
  expect(days.at(-1)).toMatchObject({ day: 200, changes: 1, landings: 1, reviews: 0, agents: 0 });
  expect(days.at(-41)).toMatchObject({ day: 160, reviews: 1 });
});

describe("answering a request", () => {
  it("takes words alone, except where whose plan pays must be chosen", () => {
    const choices = [{ id: "keep", label: "Keep it", primary: true }];
    expect(wordsAnswer(request({ kind: "question", options: [] }))).toBe(true);
    expect(wordsAnswer(request({ kind: "plan", options: choices }))).toBe(true);
    expect(wordsAnswer(request({ kind: "credential", options: choices }))).toBe(false);
    // The provider's approval takes one of its decisions; words go with it as a note.
    expect(wordsAnswer(request({ kind: "approval", thread_request: "req_1", options: choices }))).toBe(false);
  });

  it("reads what an approval asks to run, and why", () => {
    const body = "Run `pnpm test`\n\n```\npnpm test --run\n```\n\nWhy: to check the fix";
    expect(approvalOf(request({ kind: "approval", title: "@rev asks to go ahead: Run `pnpm test`", body }))).toEqual({ what: "Run `pnpm test`", command: "pnpm test --run", files: [], why: "to check the fix" });
    expect(approvalOf(request({ kind: "approval", body: "Edit files\n\n- src/a.ts\n- src/b.ts" }))).toMatchObject({ command: null, files: ["src/a.ts", "src/b.ts"], why: null });
    // A platform card that changes something names it as it is, with no project.
    expect(platformWords({ approval: "apr_1", tool: null, product: "redis", action: "delete", resource: "rds_1", outside: false, creates: false, name: null, project: null, environment: null })).toBe("Delete Redis rds_1");
  });
});
