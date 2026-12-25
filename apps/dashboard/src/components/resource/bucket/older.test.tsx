import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import { storageApi, type Bucket, type ObjectInfo } from "@/lib/storage-api";
import type { Can } from "../page";
import { BucketHere, tellServer, useBucket } from "./data";
import { Files } from "./files";
import { Details } from "./files/details";
import { Folder } from "./folder";
import { KeyDesk } from "./keys";
import { Settings } from "./settings";

const at = vi.hoisted(() => ({ asked: { place: "files" } as Record<string, string> }));
const rights = { change: true, manage: true, contents: true };
const can: Can = { ...rights, anywhere: rights, ask: rights, in: () => can };
const project = { id: "prj_1", name: "shop", resources: [] };
const confirmAction = vi.hoisted(() => vi.fn<(message: string) => Promise<boolean>>());
vi.mock("@/components/confirm-dialog", () => ({ confirmAction }));
vi.mock("../address", async (all) => ({ ...(await all<object>()), usePageAddress: () => ({ asked: at.asked, go: () => {}, link: () => "" }) }));
vi.mock("../open", async (all) => ({ ...(await all<object>()), useOpenCard: () => ({ card: { ref: "assets", name: "assets" }, project, usedBy: [], can }) }));
vi.mock("../who-can", () => ({ WhoCan: () => null, KeysThatCan: () => null }));
vi.mock("./apps", () => ({ AppsHere: () => null, Apps: () => null }));
vi.mock("@/components/workspace/team", async (all) => ({ ...(await all<object>()), useProjectPeople: () => ({ people: [], unseen: [] }) }));

// As main's server answers it before rules for folders: no `folders`, and lists without `hidden`.
const bucket = { id: "b_1", name: "assets", region: "auto", public: true, recover_days: 7, created_at: 1, parent: null, branches: [], objects: 3, bytes: 60, trash_bytes: 0, versioning: null, object_lock: null, versions: 0, version_bytes: 0, tags: {}, cors: [], lifecycle: [], logging: null, website: null, website_url: null, notifications: { configurations: [], event_bridge: false, webhook_secret: null, backlog: {} }, replication: null, policy: null, policy_public: false, public_access_block: null, file_size_limit: null, allowed_mime_types: null, url: "https://s3.example/assets", endpoint: "https://s3.example", public_url: null, cdn: null } as unknown as Bucket;
const file = (key: string, size = 10) => ({ key, size, etag: "", content_type: null, last_modified: 1_700_000_000_000 });
const all = [file("logo.png"), file("photos/a/cat.jpg", 20), file("photos/a/dog.jpg", 30)];
const HAS = /^\/v1\/storage(\/keys(\/[^/]+)?|\/buckets(\/[^/]+(\/(branches|objects|versions|object|delete|download|thumbnail|upload|presign|trash|trash\/restore|usage))?)?)?$/;

let asked: string[];
let deleted: { key: string; deleted_at: number; size: number; expires_at: number }[];
beforeEach(() => {
  forgetKnown();
  at.asked = {};
  Element.prototype.scrollTo ??= () => {};
  confirmAction.mockReset().mockResolvedValue(true);
  [asked, deleted] = [[], []];
  window.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {} })) as never;
  vi.stubGlobal("fetch", async (url: string, how?: RequestInit) => {
    const { pathname, searchParams: q } = new URL(url, "http://roll.test");
    asked.push(`${how?.method ?? "GET"} ${pathname}`);
    const say = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
    if (pathname.endsWith("/objects")) {
      const under = all.filter((o) => o.key.startsWith(q.get("prefix") ?? ""));
      if (!q.get("delimiter")) return say(q.get("cursor") ? { objects: under.slice(2), prefixes: [], next_cursor: null } : { objects: under.slice(0, 2), prefixes: [], next_cursor: under.length > 2 ? "2" : null });
      const rest = (k: string) => k.slice((q.get("prefix") ?? "").length);
      return say({ objects: under.filter((o) => !rest(o.key).includes("/")), prefixes: [...new Set(under.filter((o) => rest(o.key).includes("/")).map((o) => (q.get("prefix") ?? "") + rest(o.key).split("/")[0] + "/"))], next_cursor: null });
    }
    if (pathname.endsWith("/delete")) return say({ deleted: 1 });
    if (pathname.endsWith("/trash")) return say({ objects: deleted, next_cursor: null });
    if (pathname.endsWith("/object")) return all.some((o) => o.key === q.get("key")) ? say(file(q.get("key")!)) : say({ error: "no such object" }, 404);
    if (pathname === "/v1/storage/keys") return say([{ id: "k_own", name: "mailer", permission: "write", buckets: ["assets"], created_at: 1, last_used_at: null }, { id: "k_two", name: "other", permission: "read", buckets: ["assets", "logs"], created_at: 1, last_used_at: null }]);
    if (pathname.endsWith("/assets")) return say(bucket);
    return say({});
  });
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  tellServer({ ...bucket, folders: {} });
});

/** As the page does: which server it is comes with the bucket's own answer. */
function Opened() {
  const b = useBucket("assets").value;
  return (
    <BucketHere value={b ? { main: b, bucket: b, again: async () => {} } : null}>
      <Folder value={{ folder: "", visit: () => {} }}>
        <KeyDesk bucket="assets" known={!!b}>
          {b && (at.asked.place === "files" ? <Files /> : <Settings />)}
        </KeyDesk>
      </Folder>
    </BucketHere>
  );
}
const page = (of: "files" | "settings") => {
  at.asked = { ...at.asked, place: of };
  return render(<Opened />);
};
const onlyWhatItHas = () => expect(asked.map((a) => a.split(" ")[1]).filter((p) => p.startsWith("/v1/storage") && !HAS.test(p))).toEqual([]);

it("lists, finds and deletes on a server from before rules for folders, and asks nothing it doesn't have", async () => {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(600);
  page("files");
  expect(await screen.findByRole("row", { name: /logo\.png/ })).toBeInTheDocument();
  // The bucket is public, so its files are said to be.
  expect(screen.queryByLabelText("Private")).toBeNull();
  // Once it's deleted nothing offers to undo it: that server can't.
  fireEvent.pointerDown(screen.getByRole("checkbox", { name: "Select logo.png" }), { button: 0 });
  fireEvent.pointerUp(window);
  fireEvent.keyDown(screen.getByRole("grid"), { key: "Delete" });
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Delete" }));
  expect(await screen.findByText("logo.png deleted")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Undo" })).toBeNull();
  // Both pages of names are read, and a folder that goes over the edge of one is there once.
  fireEvent.change(screen.getByRole("textbox", { name: "Find a file or folder" }), { target: { value: "a" } });
  await waitFor(() => expect(screen.getAllByRole("row").filter((r) => r.dataset.i).map((r) => r.dataset.folder ?? "file")).toEqual(["photos/a/", "file"]));
  onlyWhatItHas();
});

it("gives a public picture's address in another size, though that server says of no file that it's public", async () => {
  tellServer(bucket);
  vi.spyOn(storageApi, "object").mockResolvedValue({ ...file("logo.png"), content_type: "image/png", parts: 1, metadata: {}, tags: {} } as unknown as ObjectInfo);
  const item = { path: "logo.png", name: "logo.png", dir: false, open: true, bytes: 10, at: 1_700_000_000_000, type: "image/png" };
  render(<Details bucket={{ ...bucket, api_public_url: "https://api.example/storage/v1/object/public/assets" }} item={item} pictures={false} close={() => {}} remove={() => {}} changed={() => {}} />);
  expect(await screen.findByText("api.example/storage/v1/render/image/public/assets/logo.png?width=480")).toBeInTheDocument();
});

it("has the settings that server has, with the keys of this bucket, and leaves out the rest", async () => {
  page("settings");
  expect(await screen.findByText("mailer")).toBeInTheDocument();
  expect(screen.getByText("A key for several buckets opens it too")).toBeInTheDocument();
  expect(screen.queryByText("Opened files")).toBeNull();
  expect(screen.queryByText("Signed addresses")).toBeNull();
  expect(screen.queryByText("Except these folders")).toBeNull();
  onlyWhatItHas();
});

it("brings back one file as that server does, and asks first where a newer one has its name", async () => {
  deleted = [{ key: "logo.png", deleted_at: 5, size: 1, expires_at: Date.now() + 1e6 }];
  const back = vi.spyOn(storageApi, "restore");
  at.asked = { place: "files", show: "trash" };
  confirmAction.mockResolvedValueOnce(false);
  page("files");
  fireEvent.click(await screen.findByRole("button", { name: "Bring back" }));
  await waitFor(() => expect(confirmAction).toHaveBeenCalledWith(expect.stringContaining("A newer file has that name now, and goes to the trash"), expect.anything()));
  expect(back).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Bring back" }));
  await waitFor(() => expect(back).toHaveBeenCalledWith("assets", "logo.png", 5));
  onlyWhatItHas();
});
