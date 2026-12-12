import { renderHook, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { comment } from "@/test/bots";

const bots = vi.hoisted(() => ({ comments: vi.fn(), sessions: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("../repo/live", () => ({ useRepoBotEvents: () => false }));

const { useConversation } = await import("./use-conversation");

describe("an issue's served comments", () => {
  it("shows them at once, then what the viewer reads", async () => {
    const served = [comment({ id: "cmt_1", body: "Served" })];
    const read = [...served, comment({ id: "cmt_2", body: "Newer" })];
    let answer: (c: typeof read) => void = () => {};
    bots.comments.mockReturnValue(new Promise((r) => (answer = r)));
    bots.sessions.mockResolvedValue([]);
    const subject = { kind: "work" as const, id: "wrk_1", repo: "acme/web" };
    const { result } = renderHook(() => useConversation(subject, null, served));
    // No loading state between the served page and the browser's own read.
    expect(result.current.state).toMatchObject({ status: "ready", comments: served });
    answer(read);
    await waitFor(() => expect(result.current.state).toMatchObject({ status: "ready", comments: read }));
  });
});
