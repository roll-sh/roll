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
    await api.mentionable("acme/web", "re");
    await api.answer("acme", "brq_1", { option: "keep" });
    await api.delegate("wi_1", "bot_rev");
    const asked = fetch.mock.calls.map(([url, init]) => `${init?.method} ${String(url).replace("http://roll.test", "")}`);
    expect(asked).toEqual([
      "GET /v1/code/owners/acme/bots",
      "GET /v1/code/work/wi_1/bot-sessions",
      "GET /v1/code/repos/acme/web/mentionable?q=re",
      "POST /v1/code/agents/acme/bots/requests/brq_1/answer",
      "PATCH /v1/code/work/wi_1",
    ]);
  });
});

it("writes a bot as its owner's repos and everyone else do", () => {
  expect(botHref("acme", "rev")).toBe("/acme/@rev");
  expect(mentionOf({ owner: "acme", handle: "rev" }, "acme/web")).toBe("@rev");
  expect(mentionOf({ owner: "acme", handle: "rev" }, "ada/slugify")).toBe("@acme/rev");
});
