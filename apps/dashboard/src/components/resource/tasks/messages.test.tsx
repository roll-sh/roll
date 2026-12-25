import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import { forgetKnown } from "@/lib/known";
import { call, callQuiet } from "@/lib/roll-api";
import { OpenCard } from "../open";
import { OpenTasks } from "./data";
import { Messages } from "./messages";

const page = vi.hoisted(() => ({ asked: {} as Record<string, string> }));
vi.mock("@/lib/roll-api", async (whole) => ({ ...(await whole<object>()), call: vi.fn(), callQuiet: vi.fn() }));
vi.mock("../address", async (whole) => ({ ...(await whole<object>()), usePageAddress: () => ({ asked: page.asked, go: () => {}, link: () => "#" }) }));

beforeEach(() => {
  forgetKnown();
  const read = async (path: string) => (path.includes("/messages") ? { items: [], cursor: null } : path.includes("/usage") ? { period: { days: 30, start_day: 0, end_day: 29 }, daily: [] } : []);
  vi.mocked(callQuiet).mockReset().mockImplementation(read as never);
  vi.mocked(call).mockReset().mockImplementation((async (method: string, path: string) => (method === "GET" ? read(path) : { canceled: 3 })) as never);
});
function open(asked: Record<string, string>) {
  page.asked = asked;
  const tasks = { base: "/t/tsk_1/v1/tasks", fns: [], busy: null, begin: () => {}, act: async (_: string, __: string, work: () => Promise<unknown>) => ({ got: await work() }) };
  return render(
    <OpenCard value={{ card: { kind: "tasks", ref: "tsk_1", name: "jobs" }, project: { resources: [] }, can: { change: true, manage: true, contents: true }, usedBy: [] } as never}>
      <OpenTasks value={tasks as never}>
        <Messages />
        <ConfirmHost />
      </OpenTasks>
    </OpenCard>,
  );
}
const sent = () => vi.mocked(call).mock.calls.filter(([method]) => method !== "GET");
const button = () => screen.findByRole("button", { name: "Cancel all that wait" });

it("cancels only what waits in the chosen queue, topic or label, and only after a yes", async () => {
  for (const [of, whose] of [[{ queue: "emails" }, "in emails"], [{ topic: "orders" }, "from the topic orders"], [{ label: "bulk", queue: "emails" }, "in emails with the label bulk"]] as const) {
    vi.mocked(call).mockClear();
    const shown = open(of);
    fireEvent.click(await button());
    expect(await screen.findByText(new RegExp(`Cancel every message that waits ${whose}\\?`))).toBeInTheDocument();
    expect(screen.getByText(/Those being sent now may still arrive/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Go back" }));
    await waitFor(() => expect(screen.queryByText(/Cancel every message/)).toBeNull());
    expect(sent()).toEqual([]);
    fireEvent.click(await button());
    fireEvent.click(await screen.findByRole("button", { name: "Cancel them all" }));
    await waitFor(() => expect(sent()).toEqual([["POST", "/t/tsk_1/v1/tasks/messages/cancel", of]]));
    shown.unmount();
  }
  // With nothing chosen it's all of them, which takes the typed word.
  vi.mocked(call).mockClear();
  open({});
  fireEvent.click(await button());
  const yes = await screen.findByRole("button", { name: "Cancel them all" });
  expect(yes).toBeDisabled();
  fireEvent.change(screen.getByRole("textbox", { name: /Type cancel/ }), { target: { value: "cancel" } });
  fireEvent.click(yes);
  await waitFor(() => expect(sent()).toEqual([["POST", "/t/tsk_1/v1/tasks/messages/cancel", { all: true }]]));
});
