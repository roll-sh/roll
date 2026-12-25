import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { storageApi, type Bucket, type ObjectVersion } from "@/lib/storage-api";

const confirmAction = vi.hoisted(() => vi.fn<(message: string) => Promise<boolean>>());
vi.mock("@/components/confirm-dialog", () => ({ confirmAction }));
const { GoneDetails } = await import("./details");

const at = Date.UTC(2026, 11, 20);
const version = (version_id: string, is: Partial<ObjectVersion> = {}): ObjectVersion => ({ key: "logs/a.txt", version_id, is_latest: false, delete_marker: false, size: 1024, etag: "", last_modified: at, ...is });
const bucket = { name: "assets", versioning: "Enabled", recover_days: 0 } as unknown as Bucket;
beforeEach(() => {
  vi.restoreAllMocks();
  confirmAction.mockReset().mockResolvedValue(true);
  vi.spyOn(storageApi, "versions").mockResolvedValue({ versions: [version("v3", { is_latest: true, delete_marker: true, size: 0 }), version("v2"), version("v1"), version("x", { key: "logs/a.txt.bak" })], hidden: { objects: 0, prefixes: 0 }, next_cursor: null });
});
const open = async () => {
  render(<GoneDetails bucket={bucket} path="logs/a.txt" mayDelete close={() => {}} changed={() => {}} />);
  fireEvent.click(await screen.findByRole("button", { name: "Delete all" }));
};

it("deletes every version of a deleted file and only of that one, and lets go of its name last", async () => {
  const gone = vi.spyOn(storageApi, "deleteObject").mockResolvedValue({ deleted: "logs/a.txt" });
  await open();
  expect(await screen.findByText("2 versions deleted.")).toBeInTheDocument();
  expect(confirmAction.mock.calls[0][0]).toBe("Delete all 2 versions of a.txt? 2.0 KB. Nothing of it can be brought back then.");
  expect(gone.mock.calls.map((c) => c[2])).toEqual(["v1", "v2", "v3"]);
});

it("asks before one version goes, also where the trash keeps it", async () => {
  const gone = vi.spyOn(storageApi, "deleteObject").mockResolvedValue({ deleted: "logs/a.txt" });
  confirmAction.mockResolvedValueOnce(false);
  render(<GoneDetails bucket={{ ...bucket, recover_days: 7 }} path="logs/a.txt" mayDelete close={() => {}} changed={() => {}} />);
  const [one] = await screen.findAllByRole("button", { name: /^Delete the version of/ });
  fireEvent.click(one);
  await waitFor(() => expect(confirmAction.mock.calls[0][0]).toMatch(/^Delete the version of .*\? 1\.0 KB\. It's in the trash for 7 days and can be brought back until then\. The other versions stay\.$/));
  expect(gone).not.toHaveBeenCalled();
  fireEvent.click(one);
  await waitFor(() => expect(gone).toHaveBeenCalledTimes(1));
});

it("keeps a deleted file listed while one of its versions is locked", async () => {
  const gone = vi.spyOn(storageApi, "deleteObject").mockImplementation(async (_b, _k, v) => {
    if (v === "v1") throw new Error("it's locked");
    return { deleted: "logs/a.txt" };
  });
  await open();
  await waitFor(() => expect(screen.getByText("1 version is still there. It's locked")).toBeInTheDocument());
  expect(gone.mock.calls.map((c) => c[2])).not.toContain("v3");
});
