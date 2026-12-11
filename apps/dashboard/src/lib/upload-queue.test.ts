// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { uploadObject } from "./storage-api";
import { cancelUpload, enqueue, resetUploads, retryUpload, useUploads } from "./upload-queue";
import { act, renderHook } from "@testing-library/react";

/** Each upload waits for its test to finish or fail it. */
const running = new Map<string, { done: () => void; fail: (e: Error) => void; signal?: AbortSignal }>();
vi.mock("./storage-api", () => ({
  uploadObject: vi.fn(
    (_bucket: string, key: string, _file: Blob, _progress: unknown, signal?: AbortSignal) =>
      new Promise((done, fail) => {
        running.set(key, { done: () => done({}), fail, signal });
        signal?.addEventListener("abort", () => fail(new Error("upload cancelled")));
      }),
  ),
}));

const file = (name: string) => ({ file: new File(["x"], name), key: name });
const settle = () => act(() => new Promise<void>((r) => setTimeout(r, 0)));

/** Files dropped on a bucket go up three at a time whatever page is open; each can be stopped or
 *  tried again. */
it("uploads three at a time, and cancels and retries one file", async () => {
  resetUploads();
  const { result } = renderHook(() => useUploads("assets"));
  act(() => enqueue("assets", ["a", "b", "c", "d", "e"].map(file)));
  expect(vi.mocked(uploadObject)).toHaveBeenCalledTimes(3);
  // A queued one cancelled never starts; a running one cancelled is aborted.
  act(() => cancelUpload(result.current.find((u) => u.key === "e")!.id));
  act(() => cancelUpload(result.current.find((u) => u.key === "a")!.id));
  expect(running.get("a")?.signal?.aborted).toBe(true);
  await settle();
  // Its place goes to the next queued one.
  expect([...running.keys()]).toEqual(["a", "b", "c", "d"]);
  running.get("b")!.fail(new Error("403 denied"));
  running.get("c")!.done();
  await settle();
  expect(result.current.map((u) => [u.key, u.state])).toEqual([["a", "cancelled"], ["b", "error"], ["c", "done"], ["d", "uploading"], ["e", "cancelled"]]);
  act(() => retryUpload(result.current.find((u) => u.key === "b")!.id));
  expect(result.current.find((u) => u.key === "b")?.state).toBe("uploading");
  expect(vi.mocked(uploadObject)).toHaveBeenCalledTimes(5);
});
