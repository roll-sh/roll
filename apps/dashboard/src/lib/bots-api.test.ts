import { afterEach, describe, expect, it, vi } from "vitest";
import { botHref, createBotsApi, mentionOf } from "./bots-api";

afterEach(() => vi.unstubAllGlobals());

const answer = (status: number, body: unknown) => vi.fn(async (_url: string, _init?: RequestInit) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } }));

describe("the bots client", () => {
  it("reads a roll without bots as none, and fails on anything else", async () => {
    const api = createBotsApi("http://roll.test");
    vi.stubGlobal("fetch", answer(404, { error: "not found" }));
    expect(await api.ownerBots("acme")).toBeNull();
    expect(await api.comments({ kind: "change", id: "chg_1" })).toBeNull();
    // rolld's gate answers a route it doesn't know with 401 to nobody and 403 to a person.
    vi.stubGlobal("fetch", answer(403, { error: "operator only" }));
    expect(await api.comments({ kind: "change", id: "chg_1" })).toBeNull();
    vi.stubGlobal("fetch", answer(500, { error: "boom" }));
    await expect(api.ownerBots("acme")).rejects.toThrow("boom");
  });

  it("asks the routes of the contract", async () => {
    const fetch = answer(200, []);
    vi.stubGlobal("fetch", fetch);
    const api = createBotsApi("http://roll.test");
    await api.ownerBots("acme");
    await api.sessions({ kind: "work", id: "wi_1" });
    await api.comments({ kind: "change", id: "chg_1" });
    await api.answer("acme", "brq_1", { option: "keep" });
    await api.answer("acme", "brq_2", { text: "use the staging bucket" });
    await api.delegate("wi_1", "bot_rev");
    await api.bots("acme");
    await api.options("acme");
    await api.create("acme", { handle: "rev", display_name: "Rev", avatar: { kind: "generated", seed: "x" } } as Parameters<typeof api.create>[1]);
    await api.patch("acme", "rev", { budget: { monthly_usd: null, session_usd: null, turn_minutes: 60 } });
    await api.startSession("acme", "rev", { subject: { kind: "work", id: "wi_1" }, message: "hi", key: "k1" });
    await api.chat("acme", "rev");
    await api.chat("acme", "rev", 43);
    await api.say("acme", "rev", { message: "why does clsx(0) drop the zero?", key: "k3" });
    await api.stopChat("acme", "rev");
    await api.freshChat("acme", "rev");
    await api.readChat("acme", "rev");
    await api.message("acme", "rev", "bss_1", { message: "also the docs", key: "k2" });
    await api.stop("acme", "rev", "bss_1");
    await api.pause("acme", "rev");
    await api.resume("acme", "rev");
    await api.estop("acme", "rev", true);
    await api.estopAll("acme", false);
    await api.revision("acme", "rev", 3);
    await api.setInstructions("acme", "rev", "Be brief.", 3);
    await api.usage("acme", "rev", "2026-12");
    await api.audit("acme", "rev", 120);
    await api.ownerAudit("acme");
    await api.settings("acme");
    await api.me("acme");
    await api.seats("acme", "2026-12");
    await api.inbox();
    await api.pool("acme");
    await api.createPool("acme", { host: { kind: "machine", id: "mch_1" } });
    await api.patchPool("acme", { strategy: "fill_first", when_limited: "fallback", fallback_endpoint: "ep_1" });
    await api.startSignin("acme", "claude");
    await api.signin("acme", "psi_1");
    await api.finishSignin("acme", "psi_1", { sealed: { v: 1 } as never });
    await api.cancelSignin("acme", "psi_1");
    await api.patchAccount("acme", "pac_1", { priority: 3 });
    await api.removeAccount("acme", "pac_1");
    await api.removePool("acme");
    await api.goal("wi_1");
    await api.plan("wi_1");
    await api.approvePlan("wi_1", 2);
    await api.schedules("acme", "rev");
    await api.addSchedule("acme", "rev", { message: "List the flaky tests", cron: "0 9 * * 1-5" });
    await api.editSchedule("acme", "rev", "bsc_1", { enabled: false });
    await api.removeSchedule("acme", "rev", "bsc_1");
    await api.addSchedule("acme", "rev", { message: "Ship the release notes", at: 1_797_000_000, only_if: "default_branch_moved" });
    await api.undoAction("acme", "lead", "bac_1");
    await api.patch("acme", "fixer", { reports_to: "lead" });
    await api.digest("2026-12-07");
    const asked = fetch.mock.calls.map(([url, init]) => `${init?.method} ${String(url).replace("http://roll.test", "")}${init?.body ? ` ${init.body}` : ""}`);
    expect(asked).toEqual([
      "GET /v1/code/owners/acme/bots",
      "GET /v1/code/work/wi_1/bot-sessions",
      "GET /v1/code/changes/chg_1/comments",
      'POST /v1/code/agents/acme/bots/requests/brq_1/answer {"option":"keep"}',
      // A request without options takes words alone.
      'POST /v1/code/agents/acme/bots/requests/brq_2/answer {"text":"use the staging bucket"}',
      'PATCH /v1/code/work/wi_1 {"delegate":"bot_rev"}',
      "GET /v1/code/agents/acme/bots",
      "GET /v1/code/agents/acme/bots/options",
      'POST /v1/code/agents/acme/bots {"handle":"rev","display_name":"Rev","avatar":{"kind":"generated","seed":"x"}}',
      'PATCH /v1/code/agents/acme/bots/rev {"budget":{"monthly_usd":null,"session_usd":null,"turn_minutes":60}}',
      // A session is work on a change or an issue; the person's one chat is `…/chat`.
      'POST /v1/code/agents/acme/bots/rev/sessions {"subject":{"kind":"work","id":"wi_1"},"message":"hi","key":"k1"}',
      "GET /v1/code/agents/acme/bots/rev/chat",
      // Older turns: the page before the turn `before`.
      "GET /v1/code/agents/acme/bots/rev/chat?before=43",
      'POST /v1/code/agents/acme/bots/rev/chat {"message":"why does clsx(0) drop the zero?","key":"k3"}',
      "POST /v1/code/agents/acme/bots/rev/chat/stop {}",
      "POST /v1/code/agents/acme/bots/rev/chat/fresh {}",
      "POST /v1/code/agents/acme/bots/rev/chat/read {}",
      'POST /v1/code/agents/acme/bots/rev/sessions/bss_1/messages {"message":"also the docs","key":"k2"}',
      "POST /v1/code/agents/acme/bots/rev/sessions/bss_1/stop {}",
      "POST /v1/code/agents/acme/bots/rev/pause {}",
      "POST /v1/code/agents/acme/bots/rev/resume {}",
      'POST /v1/code/agents/acme/bots/rev/estop {"on":true}',
      'POST /v1/code/agents/acme/bots/estop {"on":false}',
      "GET /v1/code/agents/acme/bots/rev/instructions/3",
      'PUT /v1/code/agents/acme/bots/rev/instructions {"text":"Be brief.","base_rev":3}',
      "GET /v1/code/agents/acme/bots/rev/usage?month=2026-12",
      // Older audit rows are those before an id.
      "GET /v1/code/agents/acme/bots/rev/audit?before=120",
      "GET /v1/code/agents/acme/bots/audit",
      "GET /v1/code/agents/acme/bots/settings",
      "GET /v1/code/agents/acme/bots/me",
      "GET /v1/code/agents/acme/bots/seats?month=2026-12",
      "GET /v1/code/bots/inbox",
      "GET /v1/code/agents/acme/bots/pool",
      // A pool is on one of the org's machines: a sandbox can't host one yet.
      'POST /v1/code/agents/acme/bots/pool {"host":{"kind":"machine","id":"mch_1"}}',
      'PATCH /v1/code/agents/acme/bots/pool {"strategy":"fill_first","when_limited":"fallback","fallback_endpoint":"ep_1"}',
      'POST /v1/code/agents/acme/bots/pool/signins {"provider":"claude"}',
      "GET /v1/code/agents/acme/bots/pool/signins/psi_1",
      // The pasted address goes only as the box sealed to the pool's machine.
      'POST /v1/code/agents/acme/bots/pool/signins/psi_1/finish {"sealed":{"v":1}}',
      "DELETE /v1/code/agents/acme/bots/pool/signins/psi_1",
      'PATCH /v1/code/agents/acme/bots/pool/accounts/pac_1 {"priority":3}',
      "DELETE /v1/code/agents/acme/bots/pool/accounts/pac_1",
      "DELETE /v1/code/agents/acme/bots/pool",
      "GET /v1/code/work/wi_1/goal",
      "GET /v1/code/work/wi_1/plan",
      'POST /v1/code/work/wi_1/plan/approve {"rev":2}',
      "GET /v1/code/agents/acme/bots/rev/schedules",
      // Its time zone is UTC and it's on when not said.
      'POST /v1/code/agents/acme/bots/rev/schedules {"message":"List the flaky tests","cron":"0 9 * * 1-5"}',
      'PATCH /v1/code/agents/acme/bots/rev/schedules/bsc_1 {"enabled":false}',
      "DELETE /v1/code/agents/acme/bots/rev/schedules/bsc_1",
      // Once, at a minute, and only when the default branch moved.
      'POST /v1/code/agents/acme/bots/rev/schedules {"message":"Ship the release notes","at":1797000000,"only_if":"default_branch_moved"}',
      "POST /v1/code/agents/acme/bots/lead/actions/bac_1/undo {}",
      'PATCH /v1/code/agents/acme/bots/fixer {"reports_to":"lead"}',
      "GET /v1/code/bots/digest?date=2026-12-07",
    ]);
  });

  it("asks the repo's mention list, and reads a roll without bots as none", async () => {
    const fetch = answer(200, [{ kind: "bot", id: "bot_rev", name: "rev", owner: "acme", display_name: "Rev", role: "Reviews", avatar: null, busy: 1, hold: null }]);
    vi.stubGlobal("fetch", fetch);
    const api = createBotsApi("http://roll.test");
    expect((await api.mentionable("acme/web", "re"))?.map((o) => [o.kind, o.id, o.busy])).toEqual([["bot", "bot_rev", 1]]);
    expect(String(fetch.mock.calls[0][0])).toBe("http://roll.test/v1/code/repos/acme/web/mentionable?q=re");
    vi.stubGlobal("fetch", answer(404, { error: "not found" }));
    expect(await api.mentionable("acme/web", "")).toBeNull();
  });
});

it("writes a bot as its owner's repos and everyone else do", () => {
  expect(botHref("acme", "rev")).toBe("/acme/@rev");
  expect(mentionOf({ owner: "acme", handle: "rev" }, "acme/web")).toBe("@rev");
  expect(mentionOf({ owner: "acme", handle: "rev" }, "ada/slugify")).toBe("@acme/rev");
});
