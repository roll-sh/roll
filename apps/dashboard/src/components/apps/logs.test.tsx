import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { SseOptions } from "@/lib/sse";
import { RuntimeLogs } from "./logs";

// The live tail's stream: the real `followLog` on a stream this test drives (opens, lines, drops).
const sse = vi.hoisted(() => ({ opts: null as SseOptions | null }));
vi.mock("@/lib/sse", async (orig) => ({
  ...(await orig<typeof import("@/lib/sse")>()),
  streamSse: (_url: string, opts: SseOptions) => {
    sse.opts = opts;
    return () => {};
  },
}));

const T0 = 1_760_000_000_000;
const send = (texts: string[]) =>
  act(async () => {
    for (const [i, text] of texts.entries()) sse.opts!.onEvent({ event: "message", data: JSON.stringify({ t: T0 + i, stream: "stdout", instance: "i-1", deployment: "dep_1", text }) });
    // Lines are drawn once a frame.
    await new Promise((r) => requestAnimationFrame(r));
  });
const open = (up: boolean) => act(async () => sse.opts!.onOpen!(up));
const lines = (from: number, n: number) => Array.from({ length: n }, (_, i) => `line ${from + i}`);

describe("RuntimeLogs", () => {
  it("keeps the newest 5,000 lines, holds new ones while paused, and starts afresh on a reconnect", async () => {
    render(<RuntimeLogs service="svc_1" env="production" />);
    await open(true);
    expect(screen.getByText("live")).toBeInTheDocument();
    await send(lines(1, 5100));
    // 1,000 drawn, 4,000 more on asking: the oldest 100 are gone.
    expect(screen.getByRole("button", { name: /4,000 earlier lines/ })).toBeInTheDocument();
    expect(screen.getByText("line 5100")).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Pause" }));
    await send(["while paused"]);
    expect(screen.queryByText("while paused")).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Resume" }));
    expect(screen.getByText("while paused")).toBeInTheDocument();

    // Dropped: it says so; back, rolld sends its tail again, which replaces what was shown.
    await open(false);
    expect(screen.getByText("connecting")).toBeInTheDocument();
    await open(true);
    await send(["after the reconnect"]);
    expect(screen.getByText("after the reconnect")).toBeInTheDocument();
    expect(screen.queryByText("line 5100")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /earlier line/ })).not.toBeInTheDocument();
  });
});
