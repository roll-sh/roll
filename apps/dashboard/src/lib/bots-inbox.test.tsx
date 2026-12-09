import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { publicBot, request } from "@/test/bots";
import type { InboxItem } from "./bots-api";

const inbox = vi.hoisted(() => vi.fn());
vi.mock("./bots-api", () => ({ viewerBots: { inbox } }));

const { applyInboxEvent, resetInbox, useInbox } = await import("./bots-inbox");
const { emitBot } = await import("./bots-events");

const item = (over: Parameters<typeof request>[0] = {}): InboxItem => ({
  owner: "acme",
  bot: publicBot(),
  request: request(over),
  subject: { kind: "change", id: "chg_1", repo: "acme/web", number: 12, title: "Retry flaky uploads" },
});

const read = () => renderHook(() => useInbox(true));

afterEach(() => {
  vi.useRealTimers();
  resetInbox();
  inbox.mockReset();
});

describe("Needs you from the stream", () => {
  it("drops an answered request at once and reads a new one in, without waiting for the poll", async () => {
    inbox.mockResolvedValue([item()]);
    const view = read();
    await vi.waitFor(() => expect(view.result.current.items).toHaveLength(1));

    // Someone answered it elsewhere: it leaves as the event arrives, no read needed.
    inbox.mockClear();
    act(() => emitBot({ type: "bot_request", item: item({ state: "answered" }) }, "acme"));
    expect(view.result.current.items).toHaveLength(0);
    expect(inbox).not.toHaveBeenCalled();

    // A new one: read in with the rest (the route decides whether this viewer may answer it).
    inbox.mockResolvedValue([item({ id: "brq_2" })]);
    applyInboxEvent({ type: "bot_request", item: item({ id: "brq_2" }) });
    await vi.waitFor(() => expect(view.result.current.items.map((i) => i.request.id)).toEqual(["brq_2"]));
    view.unmount();
  });
});
