import { describe, expect, it } from "vitest";
import type { BotRow, HomeOption } from "./bots-api";
import { blockerOf, type BlockerContext } from "./bot-blocker";

const bot = (over: Partial<BotRow> = {}) =>
  ({ handle: "rev", provider: "claude", state: "active", estop: false, personal: false, waiting: null, home: { kind: "machine", id: "m_1", label: "studio" }, home_online: true, ...over }) as unknown as BotRow;
const studio = (over: Partial<HomeOption> = {}): HomeOption =>
  ({ home: { kind: "machine", id: "m_1" }, label: "studio", online: true, providers: [{ id: "claude", name: "Claude", auth: "ready", models: [] }], ...over }) as unknown as HomeOption;
const ctx = (over: Partial<BlockerContext> = {}): BlockerContext => ({ ownerStopped: false, homes: [studio()], decision: null, pauses: true, admin: true, ...over });

describe("a bot that can't run", () => {
  it("says the one thing that's wrong, with the one thing that fixes it, and nothing when it can run", () => {
    expect(blockerOf(bot(), ctx())).toBeNull();
    expect(blockerOf(bot({ home: { kind: "sandbox" } as never }), ctx({ homes: [] }))).toMatchObject({ text: "Nothing is set up to run it yet.", fix: { kind: "setup" } });
    expect(blockerOf(bot({ home_online: false }), ctx({ homes: [studio({ online: false })] }))).toMatchObject({ text: "Its computer, studio, is offline.", fix: { kind: "model" } });
    expect(blockerOf(bot(), ctx({ homes: [studio({ providers: [{ id: "claude", name: "Claude", auth: "missing", models: [] }] as never })] }))).toMatchObject({ text: "Claude isn't signed in on studio." });
    // On the gateway (or a key), the computer's own sign-in isn't what the turn runs on: a sandbox not yet made reads "missing".
    const gateway = { kind: "run", credential: { mode: "gateway", decided_by: "owner.default_credential", label: "the model gateway", provider: "claude", endpoint_id: null } } as never;
    const missing = [studio({ providers: [{ id: "claude", name: "Claude", auth: "missing", models: [] }] as never })];
    expect(blockerOf(bot(), ctx({ homes: missing, decision: gateway }))).toBeNull();
    // A turn waiting for an account on the model gateway: connecting one there is the fix.
    const waiting = { reason: "gateway_no_account", text: "Connect Claude to the model gateway: @rev runs on it, and it has no Claude account.", resume_at: null };
    expect(blockerOf(bot({ waiting } as never), ctx())).toMatchObject({ text: "Connect Claude to the model gateway: @rev runs on it, and it has no Claude account.", fix: { label: "Connect Claude to the gateway", kind: "gateway" } });
    // Paused comes before the machinery, and only someone who may resume it is offered to.
    expect(blockerOf(bot({ state: "paused", home_online: false }), ctx({ pauses: false }))).toEqual({ text: "Paused.", fix: null, until: null });
  });
});
