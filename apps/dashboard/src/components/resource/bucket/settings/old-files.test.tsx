import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { storageApi } from "@/lib/storage-api";
import type { Known } from "../data";
import type { Kept } from "./change";

const confirmAction = vi.hoisted(() => vi.fn<(message: string) => Promise<boolean>>());
vi.mock("@/components/confirm-dialog", () => ({ confirmAction }));
const bucket = { name: "assets", recover_days: 7, versioning: null, versions: 0, version_bytes: 0, trash_bytes: 0, object_lock: null, lifecycle: [] } as unknown as Known;
vi.mock("../data", async (orig) => ({ ...(await orig<typeof import("../data")>()), useHere: () => ({ main: bucket, bucket, again: async () => {} }) }));
vi.mock("../../open", async (orig) => ({ ...(await orig<typeof import("../../open")>()), useOpenCard: () => ({ can: { manage: true, contents: true, change: true } }) }));

const { OldFiles } = await import("./old-files");
const { startOf, startSaid } = await import("./parts");
const save = vi.fn((run: () => Promise<unknown>, _how: { say: string; undo?: unknown }) => run());
const kept = { kept: null, keep: vi.fn(), save, done: vi.fn() } as unknown as Kept;

const DAY = 86_400_000;
beforeEach(() => {
  vi.restoreAllMocks();
  confirmAction.mockReset();
  save.mockClear();
  vi.spyOn(storageApi, "bucket").mockImplementation(async () => bucket);
});

it("says how many files a rule deletes right away, and saves nothing when that's too many", async () => {
  vi.spyOn(storageApi, "find").mockResolvedValue({ objects: [{ size: 1024 }, { size: 1024 }], next_cursor: null } as unknown as Awaited<ReturnType<typeof storageApi.find>>);
  const saved = vi.spyOn(storageApi, "updateBucket").mockResolvedValue(bucket);
  render(<OldFiles kept={kept} />);
  fireEvent.click(screen.getByRole("button", { name: "Add a rule" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Folder" }), { target: { value: "exports" } });
  fireEvent.change(screen.getByRole("textbox", { name: "Days until files go" }), { target: { value: "30" } });

  confirmAction.mockResolvedValueOnce(false);
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(confirmAction).toHaveBeenCalledOnce());
  expect(confirmAction.mock.calls[0][0]).toMatch(/^Delete 2 files within a day\? The files are in exports\/ and older than 30 days/);
  // What was typed is still there.
  await waitFor(() => expect(screen.getByRole("button", { name: "Save" })).toBeEnabled());
  expect(saved).not.toHaveBeenCalled();

  confirmAction.mockResolvedValueOnce(true);
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(saved).toHaveBeenCalledWith("assets", { lifecycle: [expect.objectContaining({ prefix: "exports/", expire_days: 30, enabled: true })] }));
});

it("tells a folder from the start of a name", () => {
  expect(["", "/logs", "logs/", " logs-* ", "*"].map(startOf)).toEqual(["", "logs/", "logs/", "logs-", ""]);
  // What's shown of a rule can be saved again as it is.
  for (const prefix of ["", "logs/", "logs-"]) expect(startOf(startSaid(prefix))).toBe(prefix);
});

it("says what a shorter time in the trash takes before it's saved, and offers no Undo for it", async () => {
  // One clock for all: a file that stays a millisecond longer than the others counts as locked.
  const now = Date.now();
  const day = (ago: number, size: number, locked = 0) => ({ key: `f${ago}`, size, deleted_at: now - ago * DAY, expires_at: now + (locked || 7 - ago) * DAY });
  vi.spyOn(storageApi, "trash").mockResolvedValue({ objects: [day(0.5, 1024), day(2, 2048), day(5, 2048), day(6, 9999, 30)], hidden: { objects: 0, prefixes: 0 }, next_cursor: null } as unknown as Awaited<ReturnType<typeof storageApi.trash>>);
  const saved = vi.spyOn(storageApi, "updateBucket").mockResolvedValue(bucket);
  Object.assign(bucket, { versioning: "Enabled", trash_bytes: 15119 });
  render(<OldFiles kept={kept} />);
  const pick = async (days: string) => {
    fireEvent.click(screen.getByRole("button", { name: "Days in the trash" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: days }));
  };

  confirmAction.mockResolvedValueOnce(false);
  await pick("1 day");
  await waitFor(() => expect(confirmAction).toHaveBeenCalledOnce());
  expect(confirmAction.mock.calls[0][0].replaceAll("\u00a0", " ")).toBe("Keep deleted files for 1 day? What was deleted more than 1 day ago goes for good within the hour: 2 files, 4.0 KB. The rest goes 1 day after it was deleted.");
  expect(saved).not.toHaveBeenCalled();

  confirmAction.mockResolvedValueOnce(true);
  await pick("Off");
  await waitFor(() => expect(saved).toHaveBeenCalledWith("assets", { recover_days: 0 }));
  expect(confirmAction.mock.calls[1][0]).toMatch(/^Turn the trash off\? Everything in it goes for good within the hour: 3 files/);
  expect(save.mock.calls[0][1]).toMatchObject({ say: expect.stringContaining("saves only what hasn't gone yet"), undo: undefined });

  // A longer one takes nothing.
  await pick("30 days");
  await waitFor(() => expect(saved).toHaveBeenCalledWith("assets", { recover_days: 30 }));
  expect(confirmAction).toHaveBeenCalledTimes(2);
});

it("asks before a rule takes older versions that are there already", async () => {
  const v = (key: string, ago: number, is_latest: boolean) => ({ key, is_latest, delete_marker: false, size: 1024, last_modified: Date.now() - ago * DAY });
  // The second of `a` was replaced 40 days ago, the third longer; that of `b` 2 days ago.
  vi.spyOn(storageApi, "versions").mockResolvedValue({ versions: [v("a", 40, true), v("a", 50, false), v("a", 60, false), v("b", 2, true), v("b", 90, false)], hidden: { objects: 0, prefixes: 0 }, next_cursor: null } as unknown as Awaited<ReturnType<typeof storageApi.versions>>);
  const saved = vi.spyOn(storageApi, "updateBucket").mockResolvedValue(bucket);
  render(<OldFiles kept={kept} />);
  fireEvent.click(screen.getByRole("button", { name: "Add a rule" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Days until older versions go" }), { target: { value: "30" } });
  confirmAction.mockResolvedValueOnce(false);
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(confirmAction).toHaveBeenCalledOnce());
  expect(confirmAction.mock.calls[0][0]).toMatch(/^Delete 2 older versions within a day\?/);
  expect(saved).not.toHaveBeenCalled();
});

it("asks before older versions pause only while the trash is off", async () => {
  const saved = vi.spyOn(storageApi, "updateBucket").mockResolvedValue(bucket);
  Object.assign(bucket, { versioning: "Enabled", recover_days: 0, trash_bytes: 0 });
  const { rerender } = render(<OldFiles kept={kept} />);
  const pause = () => fireEvent.click(screen.getByRole("radio", { name: "Paused" }));

  confirmAction.mockResolvedValueOnce(false);
  pause();
  await waitFor(() => expect(confirmAction).toHaveBeenCalledOnce());
  expect(confirmAction.mock.calls[0][0]).toMatch(/^Pause older versions\? The trash is off.*gone at once/);
  expect(saved).not.toHaveBeenCalled();

  Object.assign(bucket, { recover_days: 7 });
  rerender(<OldFiles kept={kept} />);
  pause();
  await waitFor(() => expect(saved).toHaveBeenCalledWith("assets", { versioning: "Suspended" }));
  expect(confirmAction).toHaveBeenCalledOnce();
});
