import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Address } from "../resource/address";
import { LostCard } from "./lost-card";

vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<object>()), useNavigate: () => vi.fn() }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<object>()), loadWorkspace: vi.fn(async () => {}), useWorkspace: () => ({ projects: [], inventory: new Map(), kinds: new Set(["service"]) }) }));

const at = Date.now() - 60_000;
const answers: Record<string, unknown> = {
  "/v1/apps/services?project=prj_1&deleted=true": [{ id: "svc_1", name: "delivery", deleted_at: at, purge_at: at + 48 * 3_600_000 }],
  "/v1/apps/projects/prj_1/activity?action=deleted": [{ service: "svc_1", data: { actor: "usr_2" } }],
  "/v1/workspace/projects/prj_1/members": [{ user: "usr_2", handle: "lee", role: "admin" }],
  "/v1/workspace/projects/prj_1/events?latest=true": { events: [], next: 2 },
  "/v1/secrets/deleted": [],
};
const wrote: string[] = [];
function shown(role: "admin" | "viewer", id: string, name: string, events: object[] = []) {
  vi.stubGlobal("fetch", async (input: string | URL | Request, { method = "GET" }: RequestInit = {}) => {
    const { pathname, search } = new URL(input instanceof Request ? input.url : String(input), "http://roll.test");
    if (method !== "GET") wrote.push(`${method} ${pathname}`);
    const says = method !== "GET" ? {} : (answers[pathname + search] ?? (pathname.endsWith("/events") ? { events, next: 2 } : undefined));
    return new Response(JSON.stringify(says ?? { error: "not found" }), { status: says ? 200 : 404, headers: { "content-type": "application/json" } });
  });
  const project = { id: "prj_1", name: "shop", role, resources: [] } as unknown as WorkspaceProject;
  render(<LostCard id={id} name={name} project={project} address={{ close: vi.fn(), open: vi.fn(), get: () => `?card=${id}` } as unknown as Address} up />);
}
afterEach(() => {
  cleanup();
  forgetKnown();
  vi.unstubAllGlobals();
});

it("says who deleted the app somebody had open, and brings it back for who may", async () => {
  shown("admin", "service:svc_1", "delivery");
  expect(await screen.findByText(/^lee deleted delivery 1 minute ago\. It's gone for good in 47 hours\.$/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Bring it back" }));
  await waitFor(() => expect(wrote).toEqual(["POST /v1/apps/services/svc_1/restore"]));
  cleanup();
  shown("viewer", "service:svc_1", "delivery");
  await screen.findByText(/^lee deleted delivery/);
  expect(screen.queryByRole("button", { name: "Bring it back" })).toBeNull();
});

it("tells what was only taken off the canvas from what was deleted", async () => {
  shown("admin", "redis:rdb_1", "cache", [{ seq: 1, at, kind: "resource.removed", data: { kind: "redis", ref: "rdb_1", reason: "removed", actor: "usr_2" } }]);
  expect(await screen.findByText("lee took cache off the canvas. It isn't deleted.")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Put it back" })).toBeInTheDocument();
});
