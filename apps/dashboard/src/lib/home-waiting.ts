/**
 * What waits on a person in a project, for Home's line at the top (Linear's Inbox, gathered): the
 * alerts nobody has acknowledged and the previews someone has to look at. Access approvals and
 * bots aren't here: the header and the sidebar show those on every page.
 */

import type { OpenAlert } from "./apps-api";
import type { Attention } from "./home-overview";
import { needsYou } from "./preview-filter";
import type { Preview } from "./previews-api";
import { callQuiet } from "./roll-api";
import type { WorkspaceProject } from "./workspace-api";

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** A project's open alerts nobody acknowledged (danger), then its previews that need someone (accent). */
export function waitingIn(p: WorkspaceProject, alerts: OpenAlert[], previews: Preview[]): Attention[] {
  const out: Attention[] = [];
  const open = alerts.filter((a) => !a.acked && a.closed_at === undefined);
  if (open.length) {
    const places = new Set(open.map((a) => `${a.service}/${a.environment}`));
    out.push({
      key: `alerts:${p.id}`,
      tone: "danger",
      text: open.length === 1 ? `${open[0].about} · ${p.name}` : `${plural(open.length, "open alert", "open alerts")} in ${p.name}`,
      // One environment's: its service's page there, whose conditions say each with Acknowledge; else the project's notifications.
      href: places.size === 1 ? `/app/apps/${encodeURIComponent(open[0].service)}?env=${encodeURIComponent(open[0].environment)}` : `/app/projects/${p.id}?settings=services`,
    });
  }
  const waiting = previews.filter(needsYou).length;
  if (waiting) out.push({ key: `previews:${p.id}`, tone: "accent", text: `${plural(waiting, "preview needs", "previews need")} you in ${p.name}`, href: `/app/projects/${p.id}/previews?show=you` });
  return out;
}

/** Only a project with a service has alerts or previews, so the others cost no call. A product
 * this rolld doesn't run, or a call that fails, says nothing. */
export async function loadWaiting(projects: WorkspaceProject[]): Promise<Attention[]> {
  const asked = projects.filter((p) => p.resources.some((r) => r.kind === "service"));
  const each = await Promise.all(
    asked.map(async (p) => {
      const id = encodeURIComponent(p.id);
      const [alerts, previews] = await Promise.all([
        callQuiet<OpenAlert[]>(`/v1/apps/projects/${id}/alerts`).catch(() => []),
        callQuiet<Preview[]>(`/v1/previews?project=${id}`).catch(() => []),
      ]);
      return waitingIn(p, alerts, previews);
    }),
  );
  return each.flat();
}
