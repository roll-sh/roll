import { expect, it } from "vitest";
import type { OpenAlert } from "./apps-api";
import { pills, waitingOf } from "./home-waiting";
import type { Preview } from "./previews-api";
import type { WorkspaceProject } from "./workspace-api";

const shop = { id: "prj_shop", name: "shop", description: "", icon: null, created_at: 1, resources: [] } as WorkspaceProject;
const alert = (over: Partial<OpenAlert>) => ({ id: "alr_1", seq: 1, kind: "alert.errors", service: "svc_api", environment: "production", about: "api: errors at 12%", opened_at: 1, acked: null, escalated_at: null, ...over }) as OpenAlert;
const preview = (over: Partial<Preview>) => ({ id: "pv_1", state: "ready", desired: "active", visual_review: null, notes: { open: 0, unanswered: 0 }, ...over }) as unknown as Preview;

/** Home's line says what waits on someone, once a project, and goes where it's dealt with. */
it("says a project's unacknowledged alerts and the previews that need someone, each where it's dealt with", () => {
  expect(pills(shop, waitingOf([], [preview({})]))).toEqual([]);
  // One alert says what it is and goes to its service, in its environment; an acknowledged one has someone on it.
  expect(pills(shop, waitingOf([alert({}), alert({ id: "alr_2", acked: { by: "ada", at: 2 } })], []))).toEqual([
    { key: "alerts:prj_shop", tone: "danger", text: "api: errors at 12% · shop", href: "/app/apps/svc_api?env=production" },
  ]);
  // Several places' go to the project's notifications.
  expect(pills(shop, waitingOf([alert({}), alert({ id: "alr_2", service: "svc_web" })], []))[0]).toMatchObject({ text: "2 open alerts in shop", href: "/app/projects/prj_shop?settings=services" });
  // An unanswered note, a changed page or a fork waiting for approval; a resolved note is nobody's.
  const previews = [preview({ notes: { open: 1, unanswered: 1 } }), preview({ state: "awaiting_approval" }), preview({ notes: { open: 2, unanswered: 0 } })];
  expect(pills(shop, waitingOf([], previews))).toEqual([{ key: "previews:prj_shop", tone: "accent", text: "2 previews need you in shop", href: "/app/projects/prj_shop/previews?show=you" }]);
});
