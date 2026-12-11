// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import type { OpenAlert } from "./apps-api";
import { askNeedsYou, invitePills, pills, refreshNeedsYou, reviewPills, waitingOf } from "./home-waiting";
import { callQuiet } from "./roll-api";
import type { Preview } from "./previews-api";
import type { WorkspaceProject } from "./workspace-api";

vi.mock("./roll-api", async (actual) => ({ ...(await actual<typeof import("./roll-api")>()), callQuiet: vi.fn() }));

const shop = { id: "prj_shop", name: "shop", description: "", icon: null, created_at: 1, resources: [] } as WorkspaceProject;
const alert = (over: Partial<OpenAlert>) => ({ id: "alr_1", seq: 1, kind: "alert.errors", service: "svc_api", environment: "production", about: "api: errors at 12%", opened_at: 1, acked: null, escalated_at: null, ...over }) as OpenAlert;
const preview = (over: Partial<Preview>) => ({ id: "pv_1", state: "ready", desired: "active", visual_review: null, notes: { open: 0, unanswered: 0 }, ...over }) as unknown as Preview;

/** Home's line says what waits on someone, once a project, and goes where it's dealt with. */
it("says a project's unacknowledged alerts and the previews that need someone, each where it's dealt with", () => {
  expect(pills(shop, waitingOf([], [preview({})]))).toEqual([]);
  // One alert says what it is and goes to its service, in its environment; an acknowledged one has someone on it.
  expect(pills(shop, waitingOf([alert({}), alert({ id: "alr_2", acked: { by: "ada", at: 2 } })], []))).toEqual([
    { key: "alerts:prj_shop", tone: "danger", text: "api: errors at 12% · shop", href: "/dashboard/apps/svc_api?env=production" },
  ]);
  // Several places' go to the project's notifications.
  expect(pills(shop, waitingOf([alert({}), alert({ id: "alr_2", service: "svc_web" })], []))[0]).toMatchObject({ text: "2 open alerts in shop", href: "/dashboard/projects/prj_shop?settings=services" });
  // An unanswered note, a changed page or a fork waiting for approval; a resolved note is nobody's.
  const previews = [preview({ notes: { open: 1, unanswered: 1 } }), preview({ state: "awaiting_approval" }), preview({ notes: { open: 2, unanswered: 0 } })];
  expect(pills(shop, waitingOf([], previews))).toEqual([{ key: "previews:prj_shop", tone: "accent", text: "2 previews need you in shop", href: "/dashboard/projects/prj_shop/previews?show=you" }]);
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

/** An invite still to accept is on Home, as Linear's and Vercel's are. */
it("says an invite still to accept", () => {
  const invite = (state: string) => ({ id: `inv_${state}`, project_name: "shop", role: "developer", state });
  expect(invitePills([invite("pending"), invite("used"), invite("waiting_admin")]).map((p) => [p.text, p.href])).toEqual([["You're invited to shop as developer", "/dashboard/invites"]]);
});
