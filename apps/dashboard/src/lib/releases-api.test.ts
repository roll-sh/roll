import { afterEach, expect, it, vi } from "vitest";
import { createReleasesApi, retryWait } from "./releases-api";

/** Each request the client sends by XHR, answered by the next of `script` ("drop": never answered,
 *  as when roll can't be reached; "hold": left open for the test). */
let script: ("ok" | "drop" | "hold" | "busy")[] = [];
const sent: { method: string; url: string; size: number; xhr: FakeXhr }[] = [];
class FakeXhr {
  upload: { onprogress: ((e: { loaded: number }) => void) | null } = { onprogress: null };
  onload: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onabort: (() => void) | null = null;
  status = 0;
  statusText = "";
  responseText = "";
  withCredentials = false;
  method = "";
  url = "";
  open(method: string, url: string) {
    this.method = method;
    this.url = url;
  }
  setRequestHeader() {}
  send(body: Blob) {
    sent.push({ method: this.method, url: this.url, size: body.size, xhr: this });
    const next = script.shift() ?? "ok";
    if (next === "hold") return;
    queueMicrotask(() => {
      if (next === "drop") return this.onerror?.();
      if (next === "busy") {
        this.status = 429;
        this.responseText = JSON.stringify({ error: "too many streams open; try again shortly" });
        return this.onload?.();
      }
      this.upload.onprogress?.({ loaded: body.size });
      this.status = 204;
      this.onload?.();
    });
  }
  abort() {
    this.onabort?.();
  }
}

retryWait.ms = 0;

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  script = [];
  sent.length = 0;
});

function fakeApi() {
  vi.stubGlobal("XMLHttpRequest", FakeXhr);
  const calls: string[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
    const path = String(url);
    calls.push(`${init?.method ?? "GET"} ${path.replace("http://api.test/v1/code/repos/acme/x/releases/rel_1/assets", "")}`);
    if (path.includes("/uploads?")) return Response.json({ id: "ras_p", name: "big.bin", size: 10, part_size: 4, parts: 3 }, { status: 201 });
    if (path.endsWith("/complete")) return Response.json({ id: "ras_p", name: "big.bin", size: 10, content_type: "application/zip", downloads: 0, created_at: 1, digest: "sha256:x" }, { status: 201 });
    return new Response(null, { status: 204 });
  });
  return { api: createReleasesApi("http://api.test", "rlc_test"), calls };
}

/** A file past one request's size goes up in parts (under the proxy's 100 MB), a part roll
 *  couldn't be reached for, or that it was too busy to take, is sent again, and progress is the
 *  whole file's. */
it("sends a big file in parts, again where one didn't arrive, then finishes it", async () => {
  const { api, calls } = fakeApi();
  script = ["ok", "drop", "busy", "ok", "ok"];
  const progress: number[] = [];
  const file = new File(["0123456789"], "big.bin", { type: "application/zip" });
  const asset = await api.uploadAsset("acme/x", "rel_1", file, { partSize: 4, onProgress: (loaded) => progress.push(loaded) });
  expect(asset.id).toBe("ras_p");
  // Part 1: roll unreached, then busy (429), then taken.
  expect(sent.map((s) => `${s.url.split("/assets")[1]} ${s.size}`)).toEqual(["/ras_p/parts/0 4", "/ras_p/parts/1 4", "/ras_p/parts/1 4", "/ras_p/parts/1 4", "/ras_p/parts/2 2"]);
  expect(calls).toEqual(["POST /uploads?name=big.bin&size=10&part_size=4&content_type=application%2Fzip", "POST /ras_p/complete"]);
  expect(progress.at(-1)).toBe(10);
});

/** Stopped midway, the unfinished file goes, so its name is free again. */
it("deletes a file in parts that was stopped", async () => {
  const { api, calls } = fakeApi();
  script = ["ok", "hold"];
  const stop = new AbortController();
  const going = api.uploadAsset("acme/x", "rel_1", new File(["0123456789"], "big.bin"), { partSize: 4, signal: stop.signal });
  await vi.waitFor(() => expect(sent).toHaveLength(2));
  stop.abort();
  await expect(going).rejects.toThrow("cancelled");
  await vi.waitFor(() => expect(calls).toContain("DELETE /ras_p"));
});
