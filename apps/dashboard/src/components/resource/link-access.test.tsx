// @vitest-environment jsdom
import { fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { appsApi, type Link, type Service } from "@/lib/apps-api";
import { accessKnown, filesSaid, lendTakes, useAccessKnown } from "@/lib/linkable";
import * as notice from "@/lib/notice";
import { workspaceApi, type ProjectCan, type WorkspaceProject } from "@/lib/workspace-api";
import { AccessOf, AccessPick } from "./link-access";

vi.mock("@/lib/apps-api", async (load) => {
  const real = await load<typeof import("@/lib/apps-api")>();
  return { ...real, appsApi: { ...real.appsApi, links: vi.fn(), link: vi.fn(), service: vi.fn(), redeploy: vi.fn(), regions: vi.fn() } };
});
let project: WorkspaceProject;
let n = 0;
const env = (name: string, runs = true, ephemeral = false) => ({ name, active: runs ? { id: "dpl_1" } : null, ephemeral });
const runs = (...environments: object[]) => vi.mocked(appsApi.service).mockResolvedValue({ environments } as unknown as Service);
const as = (...can: string[]) => vi.spyOn(workspaceApi, "can").mockResolvedValue({ project: { can: [], ask: [], create: [] }, resources: { "bucket:uploads": { can, ask: [] }, "service:svc_1": { can: ["write", "deploy"], ask: [] } } } as unknown as ProjectCan);
beforeEach(() => {
  vi.clearAllMocks();
  project = { id: `prj_${n++}`, name: "shop", role: "developer", resources: [] } as unknown as WorkspaceProject;
  vi.spyOn(workspaceApi, "members").mockResolvedValue([{ handle: "maya", role: "admin" }, { handle: "lee", role: "developer" }] as never);
  vi.mocked(appsApi.links).mockResolvedValue([{ kind: "bucket", ref: "uploads", prefix: "UP", vars: [], access: "read" } as Link]);
  vi.mocked(appsApi.link).mockResolvedValue({} as Link);
});
const one = (access?: string) => render(<AccessOf app={{ id: "svc_1", name: "api" }} bucket="uploads" access={access} project={project} may changed={() => {}} />);

test("a server from before offers no choice and promises no key that only reads", () => {
  expect(accessKnown([{}])).toBe(false);
  expect([lendTakes("bucket"), lendTakes("bucket", true), lendTakes("redis")]).toEqual(["admin", "reveal", "reveal"]);
  expect(filesSaid("api", "uploads")).toContain("delete");
  one();
  expect(screen.getByText("Reads, adds and deletes files")).toBeTruthy();
  expect(screen.queryByRole("button")).toBeNull();
});

test("a project without an app asks the server itself", async () => {
  vi.mocked(appsApi.regions).mockResolvedValue([{ id: "local", name: "This server", default: true, available: true, disks: true, link_access: ["bucket"] }]);
  const { result, rerender } = renderHook(({ apps }: { apps: Service[] | null }) => useAccessKnown(apps), { initialProps: { apps: null } as { apps: Service[] | null } });
  expect([result.current, vi.mocked(appsApi.regions).mock.calls.length]).toEqual([false, 0]);
  rerender({ apps: [] });
  await waitFor(() => expect(result.current).toBe(true));
  // An app there says it for itself.
  rerender({ apps: [{} as Service] });
  expect(result.current).toBe(false);
});

test("an admin of the bucket gives more, and the link keeps its names", async () => {
  as("read", "write", "reveal", "admin");
  runs(env("production"));
  const say = vi.spyOn(notice, "showNotice");
  one("read");
  fireEvent.click(await screen.findByRole("button", { name: /Reads files/ }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Read, add and delete files" }));
  await waitFor(() => expect(appsApi.link).toHaveBeenCalledWith("svc_1", "bucket", "uploads", "UP", undefined, "write"));
  expect(await screen.findByRole("button", { name: /Reads, adds and deletes files/ })).toBeTruthy();
  // Taken back before a deploy, what runs still has its old key: no question.
  vi.mocked(appsApi.links).mockResolvedValue([{ kind: "bucket", ref: "uploads", prefix: "UP", vars: [], access: "write" } as Link]);
  say.mock.lastCall?.[0]?.action?.run();
  await waitFor(() => expect(appsApi.link).toHaveBeenLastCalledWith("svc_1", "bucket", "uploads", "UP", undefined, "read"));
  expect(screen.queryByText(/loses the bucket/)).toBeNull();
});

test("without a question, the answer still says who lost the bucket", async () => {
  as("read", "write", "reveal", "admin");
  runs(env("production", false));
  vi.mocked(appsApi.links).mockResolvedValue([{ kind: "bucket", ref: "uploads", prefix: "", vars: [], access: "write" } as Link]);
  vi.mocked(appsApi.link).mockResolvedValueOnce({ access: "read", cut_off: ["production"] } as Link);
  const say = vi.spyOn(notice, "showNotice");
  one("write");
  fireEvent.click(await screen.findByRole("button", { name: /Reads, adds and deletes files/ }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Read files" }));
  await waitFor(() => expect(say.mock.lastCall?.[0]?.text).toContain("without the bucket until its next deploy"));
});

test("others see that there is more, and who can give it", async () => {
  as("read", "write", "reveal");
  one("read");
  fireEvent.click(await screen.findByRole("button", { name: /Reads files/ }));
  const more = await screen.findByRole("menuitemradio", { name: "Read, add and delete files" });
  expect(more.getAttribute("aria-disabled")).toBe("true");
  expect((await screen.findByText(/Ask maya/)).textContent).toContain("Only an admin of shop can let an app add and delete files.");
  fireEvent.click(more);
  expect(appsApi.link).not.toHaveBeenCalled();
});

test("less is asked first, and deploys what runs right after", async () => {
  as("read", "write", "reveal", "admin");
  runs(env("production"), env("staging", false), env("pr-7", true, true));
  vi.mocked(appsApi.links).mockResolvedValue([{ kind: "bucket", ref: "uploads", prefix: "UP", vars: [], access: "write" } as Link]);
  one("write");
  const read = async () => {
    fireEvent.click(await screen.findByRole("button", { name: /Reads, adds and deletes files/ }));
    fireEvent.click(await screen.findByRole("menuitemradio", { name: "Read files" }));
    await screen.findByText(/loses the bucket until its next deploy/);
  };
  await read();
  const no = screen.getByRole("button", { name: "Cancel" });
  await waitFor(() => expect(document.activeElement).toBe(no));
  fireEvent.click(no);
  expect(appsApi.link).not.toHaveBeenCalled();
  await waitFor(() => expect(screen.queryByText(/loses the bucket/)).toBeNull());
  await read();
  fireEvent.click(screen.getByRole("button", { name: "Change and deploy" }));
  await waitFor(() => expect(vi.mocked(appsApi.redeploy).mock.calls).toEqual([["svc_1", "production"]]));
  expect(appsApi.link).toHaveBeenCalledWith("svc_1", "bucket", "uploads", "UP", undefined, "read");
});

test("with a deploy under way, the one after it is the next", async () => {
  as("read", "write", "reveal", "admin");
  runs({ ...env("production", false), latest: { id: "dpl_2", status: "building" } });
  vi.mocked(appsApi.links).mockResolvedValue([{ kind: "bucket", ref: "uploads", prefix: "", vars: [], access: "write" } as Link]);
  one("write");
  fireEvent.click(await screen.findByRole("button", { name: /Reads, adds and deletes files/ }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Read files" }));
  expect((await screen.findByText(/loses the bucket/)).textContent).toContain("deploy again once it's done");
  expect(screen.queryByRole("button", { name: "Change and deploy" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Change" }));
  await waitFor(() => expect(appsApi.link).toHaveBeenCalledTimes(1));
});

test("an app that doesn't run is changed without a question", async () => {
  as("read", "write", "reveal", "admin");
  runs(env("production", false));
  vi.mocked(appsApi.links).mockResolvedValue([{ kind: "bucket", ref: "uploads", prefix: "", vars: [], access: "write" } as Link]);
  one("write");
  fireEvent.click(await screen.findByRole("button", { name: /Reads, adds and deletes files/ }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Read files" }));
  await waitFor(() => expect(appsApi.link).toHaveBeenCalledTimes(1));
  expect(appsApi.redeploy).not.toHaveBeenCalled();
});

test("an old key that couldn't be ended is said, not that it's done", async () => {
  as("read", "write", "reveal", "admin");
  runs(env("production"));
  const link = { kind: "bucket", ref: "uploads", prefix: "", vars: [] } as unknown as Link;
  vi.mocked(appsApi.links).mockResolvedValue([{ ...link, access: "write" }]);
  vi.mocked(appsApi.link).mockResolvedValueOnce({ ...link, access: "read", old_key_works: true });
  const say = vi.spyOn(notice, "showNotice");
  one("write");
  fireEvent.click(await screen.findByRole("button", { name: /Reads, adds and deletes files/ }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Read files" }));
  fireEvent.click(await screen.findByRole("button", { name: "Change" }));
  await waitFor(() => expect(say.mock.lastCall?.[0]?.text).toContain("may still add and delete files"));
  // Tried again, it's gone.
  vi.mocked(appsApi.links).mockResolvedValue([{ ...link, access: "read", old_key_works: true }]);
  say.mock.lastCall?.[0]?.action?.run();
  await waitFor(() => expect(say.mock.lastCall?.[0]?.text).toBe("api only reads files in uploads"));
  expect(appsApi.link).toHaveBeenCalledTimes(2);
});

test("reading is picked when an app is connected, and the arrows stay inside", () => {
  const [set, outer] = [vi.fn(), vi.fn()];
  render(
    <div onKeyDown={outer}>
      <AccessPick value="read" set={set} may project={project} />
    </div>,
  );
  const read = screen.getByRole("radio", { name: "Read files" });
  expect(read.getAttribute("aria-checked")).toBe("true");
  fireEvent.keyDown(read, { key: "ArrowRight" });
  expect(set).toHaveBeenCalledWith("write");
  expect(outer).not.toHaveBeenCalled();
});
