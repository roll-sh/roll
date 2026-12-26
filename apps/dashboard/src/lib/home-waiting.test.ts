// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import type { OpenAlert } from "./apps-api";
import { act, renderHook, waitFor } from "@testing-library/react";
import { approvalPills, askNeedsYou, invitePills, pills, refreshNeedsYou, reviewPills, useInviteAsks, useNeedsYou, useReviews, waitingOf } from "./home-waiting";
import { ApiError, callQuiet } from "./roll-api";
import { secretAsksAt } from "./secrets-waiting";
import type { Preview } from "./previews-api";
import type { WorkspaceProject } from "./workspace-api";

vi.mock("./roll-api", async (actual) => ({ ...(await actual<typeof import("./roll-api")>()), callQuiet: vi.fn() }));

const shop = { id: "prj_shop", name: "shop", description: "", icon: null, created_at: 1, resources: [] } as WorkspaceProject;
const alert = (over: Partial<OpenAlert>) => ({ id: "alr_1", seq: 1, kind: "alert.errors", service: "svc_api", environment: "production", about: "api: errors at 12%", opened_at: 1, acked: null, escalated_at: null, ...over }) as OpenAlert;
const preview = (over: Partial<Preview>) => ({ id: "pv_1", state: "ready", desired: "active", visual_review: null, notes: { open: 0, unanswered: 0 }, ...over }) as unknown as Preview;

/** Home's line says what waits on someone, once a project, and goes where it's dealt with. */
it("says the previews that need someone, where that's dealt with", () => {
  expect(pills(shop, waitingOf([], [preview({})]))).toEqual([]);
  // An unanswered note, a changed page or a fork waiting for approval; a resolved note is nobody's.
  const previews = [preview({ notes: { open: 1, unanswered: 1 } }), preview({ state: "awaiting_approval" }), preview({ notes: { open: 2, unanswered: 0 } })];
  expect(pills(shop, waitingOf([], previews))).toEqual([{ key: "previews:prj_shop", tone: "accent", n: 2, text: "2 previews need you in shop", href: "/dashboard/projects/prj_shop/previews?show=you" }]);
});

/** A change to a secret that waits for somebody is on Home too, not only inside Secrets: asked of whoever may approve, also in a project without a service. */
it("asks for what waits in the secrets of the projects this person approves in", async () => {
  vi.mocked(callQuiet).mockImplementation(async (path: string) => (path.endsWith("/environments") ? [{ slug: "production", name: "Production", kind: "standard" }] : path.includes("/requests?") ? { requests: [{ id: "req_1", by: "usr_2", at: 5, items: [{ key: "STRIPE_KEY", what: ["changed"] }], waiting_on_you: true }, { id: "req_2", waiting_on_you: false }] } : []) as never);
  const one = { env: "production", id: "req_1", by: "usr_2", does: "change", what: "STRIPE_KEY", where: "Production", at: 5 };
  vi.mocked(callQuiet).mockClear();
  // roll's own admin has no role anywhere: asked about in what's theirs, not in a customer's.
  await askNeedsYou([{ ...shop, owner: "org_1" }, { ...shop, id: "prj_customer", owner: "org_2" }], undefined, new Set(["org_1"]));
  const { result: admin } = renderHook(() => useNeedsYou());
  expect([...admin.current].map(([id, w]) => [id, w.asks])).toEqual([["prj_shop", [one]]]);
  await askNeedsYou([]);
  vi.mocked(callQuiet).mockClear();
  await askNeedsYou([{ ...shop, role: "admin" }, { ...shop, id: "prj_docs", role: "developer" }]);
  expect(vi.mocked(callQuiet).mock.calls.map(([path]) => path).filter((path) => !path.startsWith("/v1/secrets/projects/prj_shop/"))).toEqual([]);
  expect(pills(shop, waitingOf([], [], [one]))).toEqual([
    { key: "asks:prj_shop", tone: "accent", n: 1, text: "1 request waits for your yes in shop's secrets", href: "/dashboard/projects/prj_shop?card=secrets&place=approvals&ask=production%3Areq_1" },
  ]);
  // Until the new page is open, today's: it picks out a change, and lists those who want to see a value.
  expect(secretAsksAt("prj_shop", [one], false)).toBe("/dashboard/projects/prj_shop/secrets?env=production&tab=requests&request=req_1");
  expect(secretAsksAt("prj_shop", [{ env: "production", id: "rvr_1", look: true }], false)).toBe("/dashboard/projects/prj_shop/secrets?env=production&tab=requests");
  const { result } = renderHook(() => useNeedsYou());
  expect(result.current.get("prj_shop")?.asks).toEqual([one]);
  // A read that fails doesn't say that nothing waits.
  const answers = vi.mocked(callQuiet).getMockImplementation()!;
  vi.mocked(callQuiet).mockRejectedValue(new ApiError("try again", 503));
  await act(() => refreshNeedsYou());
  expect(result.current.get("prj_shop")?.asks).toEqual([one]);
  // Somebody answered it here: that's heard at once. With nothing waiting, an alert that's taken doesn't ask the secrets again.
  vi.mocked(callQuiet).mockImplementation(async (path: string) => (path.endsWith("/environments") ? [{ slug: "production", kind: "standard" }] : path.includes("/requests?") ? { requests: [] } : []) as never);
  await act(() => refreshNeedsYou());
  expect(result.current.get("prj_shop")?.asks).toEqual([]);
  vi.mocked(callQuiet).mockClear();
  await act(() => refreshNeedsYou());
  expect(callQuiet).not.toHaveBeenCalled();
  // One that came in since the last read is heard when another in its project is answered.
  vi.mocked(callQuiet).mockImplementation(answers);
  await act(() => refreshNeedsYou("prj_shop"));
  expect(result.current.get("prj_shop")?.asks).toEqual([one]);
});

/** A new alert while roll is in the background reaches the person, as a new approval does; the
 * ones already open when the page loaded, and any while they're looking, don't. */
it("notifies the browser of a new alert while roll is in the background", async () => {
  const shown: { title: string; tag?: string }[] = [];
  vi.stubGlobal(
    "Notification",
    Object.assign(
      class {
        onclick: (() => void) | null = null;
        constructor(title: string, o?: NotificationOptions) {
          shown.push({ title, tag: o?.tag });
        }
      },
      { permission: "granted" },
    ),
  );
  let alerts = [alert({})];
  vi.mocked(callQuiet).mockImplementation(async (path: string) => (path.includes("/alerts") ? alerts : []) as never);
  const hidden = (yes: boolean) => Object.defineProperty(document, "visibilityState", { value: yes ? "hidden" : "visible", configurable: true });
  hidden(true);
  await askNeedsYou([{ ...shop, resources: [{ kind: "service", ref: "svc_api", x: 0, y: 0, added_at: 1 }] }]);
  expect(shown).toEqual([]);
  alerts = [alert({}), alert({ id: "alr_2", about: "api: p95 at 2.1 s" })];
  await refreshNeedsYou();
  expect(shown).toEqual([{ title: "api: p95 at 2.1 s", tag: "alr_2" }]);
  hidden(false);
  alerts = [...alerts, alert({ id: "alr_3" })];
  await refreshNeedsYou();
  expect(shown).toHaveLength(1);
  vi.unstubAllGlobals();
});

/** A pull request waiting on your review is on Home, as GitHub's review-requested:@me: the first
 *  two by name, then how many more. */
it("says what waits on your review", () => {
  const ask = (n: number) => ({ repo: "acme/web", change: `chg_${n}`, number: n, title: `Change ${n}`, required: false, requested_at: n });
  expect(reviewPills([])).toEqual([]);
  expect(reviewPills([ask(9), ask(7), ask(4), ask(2)]).map((p) => [p.text, p.href])).toEqual([
    ["Review acme/web#9: Change 9", "/acme/web/changes/9"],
    ["Review acme/web#7: Change 7", "/acme/web/changes/7"],
    ["2 more pull requests wait on your review", "/acme/web/changes/4"],
  ]);
});

it("says no review that was given in the meantime to somebody who comes back to Home", async () => {
  let waits = [{ repo: "acme/web", change: "chg_7", number: 7, title: "Change 7", required: false, requested_at: 7 }];
  vi.mocked(callQuiet).mockImplementation(async () => waits as never);
  const visit = () => renderHook(() => useReviews().value?.length);
  const first = visit();
  await waitFor(() => expect(first.result.current).toBe(1));
  first.unmount();
  waits = [];
  const now = Date.now;
  const later = vi.spyOn(Date, "now").mockImplementation(() => now() + 5_000);
  const { result } = visit();
  await waitFor(() => expect(result.current).toBe(0));
  later.mockRestore();
});

/** The top bar says "4 waiting": its four are in Home's list, and in the number above it. */
it("says every request that waits for a yes, and counts each once", () => {
  const ask = (id: string) => ({ id, text: `cursor wants to delete ${id}`, href: `/ask/${id}` });
  const said = approvalPills(["a", "b", "c", "d"].map(ask));
  expect(said.map((p) => [p.text, p.href])).toEqual([
    ["cursor wants to delete a", "/ask/a"],
    ["cursor wants to delete b", "/ask/b"],
    ["2 more requests wait for your yes", "/ask/c"],
  ]);
  expect(said.reduce((n, p) => n + (p.n ?? 1), 0)).toBe(4);
});

/** An invite still to accept is on Home, as Linear's and Vercel's are. */
it("says an invite still to accept", () => {
  const invite = (state: string) => ({ id: `inv_${state}`, to: "shop", role: "developer", state });
  expect(invitePills([invite("pending"), invite("used"), invite("waiting_admin")]).map((p) => [p.text, p.href])).toEqual([["You're invited to shop as developer", "/dashboard/invites"]]);
});

/** Whoever lost the mail, or was invited by handle, learns of an organisation's invite here alone. */
it("says an organisation's invite too, and one kind where the other can't be read", async () => {
  vi.mocked(callQuiet).mockImplementation(async (path: string) => {
    if (path === "/v1/org-invites") return [{ id: "oin_1", org_name: "acme", role: "member", state: "pending" }];
    throw new Error("no");
  });
  const { result } = renderHook(() => useInviteAsks());
  await waitFor(() => expect(invitePills(result.current.invites).map((p) => p.text)).toEqual(["You're invited to acme as member"]));
});
