import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Check, Queue } from "@/lib/code-api";
import { api, resetApi } from "@/test/api";
import { entry, info, queue, repo, T0 } from "@/test/fixtures";
import { QueueTab } from "./queue";
import type { Run } from "./shared";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));

beforeEach(() => resetApi());

const check = (name: string, status: Check["status"], summary: string | null = null): Check => ({
  name,
  status,
  source: "runner",
  url: null,
  summary,
  started_at: T0,
  finished_at: null,
});

const run: Run = async (_key, fn) => fn();

async function show(q: Queue | Error, opts: { writer?: boolean; policy?: "queue" | "post_merge" } = {}) {
  if (q instanceof Error) api.queue.mockRejectedValue(q);
  else api.queue.mockResolvedValue(q);
  const who = opts.writer === false ? info({ required: true, caller: { kind: "anonymous", owner: null } }) : info();
  const view = render(<QueueTab repo={repo({ land_policy: opts.policy ?? "queue" })} info={who} tick={0} busy={null} run={run} />);
  if (!(q instanceof Error)) await screen.findByRole("list", { name: "How a pull request lands" });
  return view;
}

const panel = (title: string) => screen.getByRole("heading", { name: title }).closest("section")!;
/** The queue in a few words, over everything. */
const headline = () => document.querySelector<HTMLElement>("[data-headline]")!;

describe("QueueTab", () => {
  it("paused: says so, and Resume asks the API then refetches", async () => {
    api.resumeQueue.mockResolvedValue(queue());
    await show(queue({ paused: true, state: "paused", entries: [entry({ number: 1 }), entry({ number: 2 })], stats: { ...queue().stats, depth: 2 } }));
    expect(headline()).toHaveTextContent("Paused, 2 waiting");
    expect(headline().querySelector(".shimmer")).toBeNull();
    const calls = api.queue.mock.calls.length;
    await userEvent.click(screen.getByRole("button", { name: "Resume" }));
    expect(api.resumeQueue).toHaveBeenCalledWith("acme/web");
    await waitFor(() => expect(api.queue.mock.calls.length).toBeGreaterThan(calls));
  });

  it("urgent ones first, then the others in order, each can be moved ahead or removed", async () => {
    api.moveLane.mockResolvedValue({} as never);
    api.dequeue.mockResolvedValue({} as never);
    await show(
      queue({
        entries: [
          entry({ number: 5, lane: "urgent", position: 1, title: "Hotfix", enqueued_by: "bob" }),
          entry({ number: 6, position: 2, title: "Feature A" }),
          entry({ number: 7, position: 3, title: "Feature B" }),
        ],
        stats: { ...queue().stats, depth: 3 },
      }),
    );
    const urgent = screen.getByRole("heading", { name: "Urgent" }).closest("section")!;
    const normal = screen.getByRole("heading", { name: "Then" }).closest("section")!;
    expect(within(urgent).getAllByRole("listitem").map((li) => li.querySelector("p")!.textContent)).toEqual(["Hotfix"]);
    expect(within(normal).getAllByRole("listitem").map((li) => li.querySelector("p")!.textContent)).toEqual(["Feature A", "Feature B"]);
    expect(within(urgent).getByText(/#5 ada, sent by bob/)).toBeInTheDocument();
    expect(within(urgent).getByRole("link")).toHaveAttribute("href", "/acme/web/changes/5");
    // Urgent entries can't move up a lane; normal ones can.
    expect(within(urgent).queryByRole("button", { name: /urgent lane/ })).toBeNull();
    await userEvent.click(within(normal).getByRole("button", { name: "Move #7 to the urgent lane" }));
    expect(api.moveLane).toHaveBeenCalledWith("chg_7", "urgent");
    await userEvent.click(within(urgent).getByRole("button", { name: "Remove #5 from the queue" }));
    expect(api.dequeue).toHaveBeenCalledWith("chg_5");
  });

  it("testing: the batch in landing order, its checks, and the waiting rest", async () => {
    const entries = [entry({ number: 1, title: "One", state: "testing" }), entry({ number: 2, title: "Two", state: "testing" }), entry({ number: 3, title: "Three" })];
    await show(
      queue({
        state: "testing",
        batch: { id: "qb_1", changes: ["chg_2", "chg_1"], tip: "cs_tip0000000", started_at: T0, state: "testing", testing_prefix: 2, checks: [check("test", "running", "412 passed"), check("lint", "success")] },
        entries,
        stats: { ...queue().stats, depth: 3 },
      }),
    );
    expect(headline()).toHaveTextContent("Testing 2 together, 1 waiting");
    expect(headline().querySelector(".shimmer")).not.toBeNull();
    const flight = panel("Testing now");
    const order = within(flight).getByRole("list", { name: /in the order they land/ });
    expect(within(order).getAllByRole("link").map((a) => a.getAttribute("title"))).toEqual(["Two", "One"]);
    expect(within(flight).getByText("412 passed")).toBeInTheDocument();
    expect(within(flight).getByText("lint")).toBeInTheDocument();
    // Batch members aren't in the waiting lanes.
    expect(within(panel("Waiting")).getAllByRole("listitem")).toHaveLength(1);
    expect(within(panel("Waiting")).getByText("Three")).toBeInTheDocument();
  });

  it("looking for the one that broke it: some are tested, the rest wait for that", async () => {
    const entries = [1, 2, 3].map((n) => entry({ number: n, state: "bisecting" }));
    await show(
      queue({
        state: "bisecting",
        batch: { id: "qb_1", changes: ["chg_1", "chg_2", "chg_3"], tip: null, started_at: T0, state: "bisecting", testing_prefix: 1, checks: [check("test", "failure")] },
        entries,
        stats: { ...queue().stats, depth: 3, batch_size: 2 },
      }),
    );
    expect(headline()).toHaveTextContent("Finding which of 3 broke it");
    const flight = panel("Testing now");
    expect(within(flight).getByText(/roll tests the first 1 of 3/)).toBeInTheDocument();
    const rows = within(within(flight).getByRole("list", { name: /in the order they land/ })).getAllByRole("listitem");
    expect(rows.map((r) => r.classList.contains("opacity-50"))).toEqual([false, true, true]);
    expect(rows.map((r) => r.textContent!.includes("Tested after these"))).toEqual([false, true, false]);
    expect(screen.getByText(/2 at a time for now/)).toBeInTheDocument();
  });

  it("recently: what landed and what was taken out, with the error and its output on demand", async () => {
    await show(
      queue({
        last_green: "cs_green00000",
        recent: [
          entry({ number: 9, title: "Broke it", state: "ejected", enqueued_at: T0, finished_at: T0 + 125, error: "test failed: 2 of 410", output: "test:\nFAIL parser.spec.ts\n  expected 3, got 4" }),
          entry({ number: 10, title: "Conflicted", state: "ejected", enqueued_at: T0, finished_at: T0 + 30, error: "conflicts with main in src/app.ts", output: null }),
          entry({ number: 8, title: "Fine", state: "landed", enqueued_at: T0, finished_at: T0 + 3720 }),
        ],
      }),
    );
    const recent = panel("Recently");
    expect(within(recent).getByText("cs_green00000")).toBeInTheDocument();
    const rows = within(recent).getAllByRole("listitem");
    expect(rows).toHaveLength(3);
    expect(rows[0]).toHaveTextContent("#9 ada, taken out after 2m");
    expect(rows[2]).toHaveTextContent("#8 ada, landed in 1h 2m");
    expect(rows[2].querySelector("details")).toBeNull();

    const failed = rows[0].querySelector("details")!;
    expect(failed).not.toHaveAttribute("open");
    expect(within(failed).getByText("Show output")).toBeInTheDocument();
    await userEvent.click(within(failed).getByText(/test failed: 2 of 410/));
    expect(failed).toHaveAttribute("open");
    expect(failed.querySelector("pre")).toHaveTextContent("FAIL parser.spec.ts expected 3, got 4");

    const conflict = rows[1].querySelector("details")!;
    expect(within(conflict).getByText("conflicts with main in src/app.ts")).toBeInTheDocument();
    expect(within(conflict).queryByText("Show output")).toBeNull();
    expect(conflict.querySelector("pre")).toBeNull();
  });
});
