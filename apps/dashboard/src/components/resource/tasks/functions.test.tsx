import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { call, callQuiet } from "@/lib/roll-api";
import { OpenCard } from "../open";
import { OpenTasks } from "./data";
import { Functions } from "./functions";

vi.mock("@/lib/roll-api", async (whole) => ({ ...(await whole<object>()), call: vi.fn(), callQuiet: vi.fn() }));
vi.mock("../address", async (whole) => ({ ...(await whole<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "#" }) }));

it("shows a function whose queue was paused by hand as paused, and resumes that queue", async () => {
  const queues = [{ name: "fn:report", paused: true, partitions: 1 }, { name: "fn:refund", paused: false, partitions: 1 }];
  const read = async (path: string) => (path.endsWith("/queues") ? queues : []);
  vi.mocked(callQuiet).mockImplementation(read as never);
  vi.mocked(call).mockImplementation((async (method: string, path: string) => (method === "GET" ? read(path) : {})) as never);
  const fns = ["report", "refund"].map((id) => ({ id, app_id: "shop", paused: false, triggers: [] }));
  const tasks = { base: "/v1/tasks", fns, busy: null, latest: {}, functions: { value: fns, again: async () => {} }, begin: () => {}, act: async (_: string, __: string, work: () => Promise<unknown>) => ({ got: await work() }) };
  render(
    <OpenCard value={{ card: { kind: "tasks", ref: "default", name: "Tasks" }, can: { change: true, manage: true, contents: true }, usedBy: [] } as never}>
      <OpenTasks value={tasks as never}>
        <Functions />
      </OpenTasks>
    </OpenCard>,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Resume" }));
  await waitFor(() => expect(vi.mocked(call).mock.calls.filter(([method]) => method === "POST")).toEqual([["POST", "/v1/tasks/queues/fn%3Areport/resume"]]));
  await waitFor(() => expect(screen.getAllByRole("button", { name: "Pause" })).toHaveLength(2));
});
