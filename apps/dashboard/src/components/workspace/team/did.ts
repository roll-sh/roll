import type { AppEvent, OpenAlert, Service } from "@/lib/apps-api";
import type { WorkspaceEvent, WorkspaceEventKind } from "@/lib/workspace-api";
import type { Deploy } from "../../resource/service/data";

/** Something somebody did in a project, from the apps' audit log, their deployments or the project's own events. */
export type Did = {
  id: string;
  /** ms. */
  at: number;
  /** Who, as the server names them: `usr_…`, `token:…`, `git:…`, `operator`. */
  who: string | null;
  /** The card it's about (`service:svc_…`), or nothing for the project itself. */
  card?: string;
  env?: string;
} & ({ audit: AppEvent } | { event: WorkspaceEvent } | { deploy: Deploy; of: readonly Deploy[] } | { /** Something was wrong; `who` took it. */ alert: OpenAlert });

const actor = (data: Record<string, unknown>) => (typeof data.actor === "string" ? data.actor : null);
export const ofAudit = (e: AppEvent): Did => ({ id: `a${e.seq}`, at: e.at, who: actor(e.data), card: e.service ? `service:${e.service}` : undefined, env: e.environment || undefined, audit: e });
export const ofDeploys = (all: readonly Deploy[]): Did[] => all.filter((d) => d.finished_at && ["active", "inactive", "removed", "failed"].includes(d.status)).map((d) => ({ id: d.id, at: d.finished_at!, who: d.person ?? d.actor, card: `service:${d.service}`, env: d.environment, deploy: d, of: all }));
/** Told where it began. */
export const ofAlert = (a: OpenAlert): Did => ({ id: a.id, at: a.opened_at, who: a.acked?.by ?? null, card: `service:${a.service}`, env: a.environment || undefined, alert: a });

/** What people do. How a resource is doing is on its card. */
export const EVENTS: WorkspaceEventKind[] = ["member.added", "member.removed", "member.role_changed", "member.deactivated", "group.role_set", "group.role_removed", "invite.sent", "invite.revoked", "project.created", "project.updated", "project.restored", "resource.placed", "resource.removed"];
/** A card somebody only moved about says nothing, nor one that's put in its spot right after it was made. */
const tidied = ({ kind, at, data }: WorkspaceEvent) =>
  (kind === "project.updated" && "secrets_at" in data) || (kind === "resource.placed" && !data.moved && typeof data.added_at === "number" && at > data.added_at);
export const ofEvents = (all: readonly WorkspaceEvent[]): Did[] =>
  all.filter((e) => !tidied(e)).map((e) => ({ id: `e${e.seq}`, at: e.at, who: actor(e.data), card: typeof e.data.ref === "string" ? `${String(e.data.kind)}:${e.data.ref}` : undefined, event: e }));

/** Somebody looked and nothing is different: in the whole log, but not among what changed. */
const looked = /^audit\.(variables\.revealed|console\.opened|exec\..*|files\.read|forms\.read|fetch\.sent|tunnel\.opened|template\.queried|image\.exported|registry\.login_made|alert\.(?:un)?acked|chat\.pressed)$/;
export const changes = (d: Did) => !("audit" in d) || !looked.test(d.audit.kind);
/** What others changed since `since`, a row a card, the newest first. */
export function newsOf(all: readonly Did[], since: number, me: string | undefined): [card: string, did: Did[]][] {
  const rows = new Map<string, Did[]>();
  for (const d of [...all].sort((a, b) => b.at - a.at)) {
    if (d.at <= since || (me && d.who === me) || !changes(d)) continue;
    rows.set(d.card ?? "", [...(rows.get(d.card ?? "") ?? []), d]);
  }
  return [...rows];
}

/** The services that got a new version since then. The rest needn't be asked. */
export const deployedSince = (services: readonly Service[], since: number) => services.filter((s) => s.environments.some((e) => !e.ephemeral && ((e.active?.created_at ?? 0) > since - 3_600_000 || e.latest?.status === "failed")));
