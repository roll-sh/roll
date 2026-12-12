import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import type { Schedule } from "@/lib/tasks-api";
import { SchedulesTab } from "./schedules";
import { ActionsProvider } from "./ui";

const nightly: Schedule = {
  id: "nightly",
  cron: "0 3 * * *",
  tz: "Europe/Berlin",
  target: { type: "publish", request: { url: "https://example.com/cron", body: { report: "daily" }, headers: { "x-team": "ops" }, retries: 5 } },
  paused: false,
  created_at: 0,
  updated_at: 0,
};
const { tasks } = vi.hoisted(() => ({ tasks: { schedules: vi.fn(), updateSchedule: vi.fn() } }));
vi.mock("@/lib/tasks-api", async (orig) => ({ ...(await orig()), tasks }));

/** A schedule is edited in place: what changed goes, its URL over the request it had (headers and
 *  retries kept), and a time zone cleared is cleared. */
it("edits a schedule in place, keeping what the form doesn't show", async () => {
  tasks.schedules.mockResolvedValue([nightly]);
  tasks.updateSchedule.mockResolvedValue(nightly);
  render(
    <MarkStateProvider>
      <ActionsProvider>
        <SchedulesTab />
      </ActionsProvider>
    </MarkStateProvider>,
  );
  const edit = await screen.findByRole("button", { name: "Edit schedule nightly" });
  await act(async () => void fireEvent.click(edit));
  expect(screen.getByDisplayValue('{"report":"daily"}')).toBeTruthy();
  fireEvent.change(screen.getByDisplayValue("0 3 * * *"), { target: { value: "0 4 * * *" } });
  fireEvent.change(screen.getByDisplayValue("Europe/Berlin"), { target: { value: "" } });
  fireEvent.change(screen.getByDisplayValue("https://example.com/cron"), { target: { value: "https://example.com/cron2" } });
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Save schedule" })));
  expect(tasks.updateSchedule).toHaveBeenCalledWith("nightly", {
    cron: "0 4 * * *",
    tz: null,
    publish: { url: "https://example.com/cron2", body: { report: "daily" }, headers: { "x-team": "ops" }, retries: 5, body_base64: undefined },
  });
  expect(screen.queryByRole("button", { name: "Save schedule" })).toBeNull();
});

/** A binary body (`body_base64`, set from the API or CLI) the form can't show survives an edit of the URL. */
it("keeps a schedule's binary body when only its URL changes", async () => {
  const binary: Schedule = { ...nightly, target: { type: "publish", request: { url: "https://example.com/cron", body_base64: "AAEC" } } };
  tasks.schedules.mockResolvedValue([binary]);
  tasks.updateSchedule.mockResolvedValue(binary);
  render(
    <MarkStateProvider>
      <ActionsProvider>
        <SchedulesTab />
      </ActionsProvider>
    </MarkStateProvider>,
  );
  const edit = await screen.findByRole("button", { name: "Edit schedule nightly" });
  await act(async () => void fireEvent.click(edit));
  fireEvent.change(screen.getByDisplayValue("https://example.com/cron"), { target: { value: "https://example.com/v2/cron" } });
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Save schedule" })));
  expect(tasks.updateSchedule).toHaveBeenLastCalledWith("nightly", { cron: "0 3 * * *", tz: "Europe/Berlin", publish: { url: "https://example.com/v2/cron", body_base64: "AAEC" } });
});
