import { act, renderHook, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Can } from "../page";
import type { Project } from "./data";
import { ownable } from "./one";
import { usePreview } from "./preview";

const server = vi.hoisted(() => ({
  read: vi.fn(async (url: string) => {
    const deep = url.endsWith("path=%2Fpayments");
    // Only Staging has this folder. What's kept out of previews isn't in the answer.
    if (url.endsWith("path=%2Fmail")) return [{ key: "SMTP_URL" }];
    if (url.includes("/folders?")) return { folders: deep ? [] : [{ path: "/payments" }], can: deep ? ["read"] : ["read", "reveal", "write"] };
    const one = (key: string, source: object = { kind: "own" }, more = {}) => ({ key, path: deep ? "/payments" : "/", source, type: "shared", version: 2, fp: "f", updated_at: 1, updated_by: "usr_1", tags: [], references: [], link: null, comment: "", expires_at: null, ...more });
    return deep ? [one("STRIPE_KEY")] : [one("DATABASE_URL"), one("SENTRY_DSN", { kind: "base", environment: "staging" }), one("SMTP_URL", { kind: "import", environment: "staging", path: "/mail" }, { path: "/mail" }), one("CDN_URL", { kind: "import", environment: "staging", path: "/web" }, { path: "/web" }), one("LOG_LEVEL", undefined, { overridden: true }), one("LOG_LEVEL", undefined, { type: "personal" })];
  }),
}));
vi.mock("./data", async (all) => ({ ...(await all<typeof import("./data")>()), read: server.read }));

const cell = { source: "own", version: 7 };
const name = (id: string, staging: object | null) => ({ id, key: id.split("/").at(-1), path: id.slice(0, id.lastIndexOf("/")) || "/", required: true, cells: { staging } });
const project = {
  envs: [{ slug: "staging", name: "Staging" }],
  previews: [{ slug: "pr-117", name: "", base: "staging" }],
  secrets: [name("/DATABASE_URL", cell), name("/SENTRY_DSN", cell), name("/ONLY_PRODUCTION", null), name("/mail/SMTP_URL", cell), name("/ONLY_STAGING", cell), name("/mail/ONLY_STAGING", cell), name("/CDN_URL", { source: "import", version: 2, updated_at: 1 })],
  folders: ["/payments", "/mail"],
  found: [],
  both: { at: 1, value: true, again: vi.fn() },
  health: { at: 1, value: [], again: vi.fn() },
  asks: { at: 1, value: [], again: vi.fn() },
  look: () => "open",
  opens: () => true,
  may: () => false,
  changed: vi.fn(),
} as unknown as Project;
const no = { change: false, contents: false, manage: false };
const can = { ...no, anywhere: no, ask: no, in: () => can } as Can;

it("a preview is the page's only environment: what it has of its own, what it reads, and what may be done by folder", async () => {
  const { result } = renderHook(() => usePreview(project, "prj_1", can, "pr-117")!);
  expect(result.current.can.anywhere.change).toBe(false);
  await waitFor(() => expect(result.current.of.both.value).toBe(true));
  // What's kept out of previews isn't listed as if it had it.
  await waitFor(() => expect(result.current.of.secrets.map((s) => s.id)).not.toContain("/mail/ONLY_STAGING"));
  const { of, beside } = result.current;
  expect(of.envs.map((e) => e.slug)).toEqual(["pr-117"]);
  expect(Object.fromEntries(of.secrets.map((s) => [s.id, s.cells["pr-117"] && (s.cells["pr-117"].personal ? "yours" : s.cells["pr-117"].source)]))).toEqual({ "/DATABASE_URL": "own", "/SMTP_URL": "import", "/LOG_LEVEL": "yours", "/payments/STRIPE_KEY": "own", "/SENTRY_DSN": null, "/mail/SMTP_URL": null, "/CDN_URL": null });
  expect(result.current.can.anywhere).toEqual({ change: true, contents: true, manage: false });
  // A value of one's own can also stand in for one it only reads.
  expect(["/DATABASE_URL", "/SENTRY_DSN", "/LOG_LEVEL", "/payments/STRIPE_KEY"].map((id) => ownable(of.within!(id.slice(0, id.lastIndexOf("/")) || "/"), of.secrets.find((s) => s.id === id)!).length)).toEqual([1, 1, 0, 0]);
  // One folder is only to read: no eye there, and no other way to write.
  expect([of.within!("/"), of.within!("/payments"), of.within!("/payments/new")].map((o) => [o.opens("pr-117"), o.may("pr-117"), o.may("staging")])).toEqual([[true, true, false], [false, false, false], [false, false, false]]);
  // Going back in Activity compares with what the preview has, not with nothing.
  expect(beside.secrets.find((s) => s.id === "/DATABASE_URL")!.cells).toMatchObject({ staging: { version: 7 }, "pr-117": { version: 2 } });
  const asked = server.read.mock.calls.length;
  act(() => of.changed());
  await waitFor(() => expect(server.read.mock.calls.length).toBeGreaterThan(asked));
  expect(project.changed).toHaveBeenCalled();
});
