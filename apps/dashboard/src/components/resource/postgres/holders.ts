import { appsApi, type Environment } from "@/lib/apps-api";
import { svc } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { ApiError, callQuiet, type Branch } from "@/lib/roll-api";
import type { Grid } from "@/lib/secrets-api";
import { foldersOf } from "@/lib/secrets-folders";
import { useOpenCard } from "../open";

/** A service in one of its environments. */
export type At = { id: string; app: string; env: string };
type App = { id: string; name: string; envs: readonly Pick<Environment, "name" | "active" | "ephemeral" | "data" | "redeploy_on_secrets">[] };
export type Holders = {
  /** The services linked to the database: they all sign in to its main branch with the one password. */
  linked: readonly { id: string; name: string }[];
  /** Whose own data this branch is. roll changes no password under them. */
  own: readonly At[];
  /** The secrets that are this password: whoever reads them gets the new one. */
  secrets: readonly string[];
  /** Not every folder was read: another secret may be this password too. */
  half?: boolean;
  /** What runs with such a secret has the old one until it's deployed again. */
  late: readonly At[];
  /** Those of them that are deployed by themselves when a secret changes. */
  follow: readonly At[];
};

const SIGNS_IN = ["url", "user", "password"];
/** Who has the password of a branch, as roll's own records say it. */
export function holdersOf(ref: string, b: Pick<Branch, "id" | "name">, linked: Holders["linked"], apps: readonly App[], grids: readonly Grid[]): Holders {
  const secrets = new Set<string>();
  const late: At[] = [];
  const follow: At[] = [];
  const all = apps.flatMap(({ id, name, envs }) => envs.map((e) => ({ e, at: { id, app: name, env: e.name } })));
  for (const { path, rows } of grids)
    for (const { key, cells } of rows)
      for (const [env, cell] of Object.entries(cells)) {
        const link = cell?.link;
        if (link?.kind !== "postgres" || link.ref !== ref || link.mode !== "live" || !SIGNS_IN.includes(link.field) || ![b.id, b.name].includes(String(link.options?.branch ?? "main"))) continue;
        secrets.add(key);
        for (const { e, at } of all) {
          if (e.name !== env || !e.active || (path !== "/" && path !== `/services/${at.id}`)) continue;
          // A linked one is deployed with the change, but for an environment with data of its own.
          if (linked.some((l) => l.id === at.id) && !e.data) continue;
          const to = e.redeploy_on_secrets ? follow : late;
          if (!to.some((o) => o.id === at.id && o.env === env)) to.push(at);
        }
      }
  return { linked, own: all.filter(({ e }) => e.data?.branches.some((d) => d.kind === "postgres" && d.ref === ref && d.branch === b.id)).map(({ at }) => at), secrets: [...secrets], late, follow };
}

export const servicesOf = ({ resources }: { resources: readonly { kind: string; ref: string }[] }) => resources.flatMap((r) => (r.kind === "service" ? [r.ref] : []));
async function app(id: string): Promise<App[]> {
  try {
    const [{ name }, envs] = await Promise.all([callQuiet<{ name: string }>(svc(id)), callQuiet<Environment[]>(`${svc(id)}/environments`)]);
    return [{ id, name, envs }];
  } catch (e) {
    // Its card is still on the canvas, and nothing runs any more.
    if (e instanceof ApiError && e.status === 404) return [];
    throw e;
  }
}
/** The environments a branch is the data of, as "web's staging". */
export async function runsOn(ref: string, b: Branch, services: readonly string[]) {
  const apps = await Promise.all(services.map(app));
  return holdersOf(ref, b, [], apps.flat(), []).own.map(({ app, env }) => `${app}'s ${env}`);
}
/** The same for every branch at once: "web's preview", by the branch's id. */
export function useRunsOn() {
  const { card, project } = useOpenCard();
  const services = servicesOf(project).sort();
  return useKnown<Readonly<Record<string, readonly string[]>>>(services.length ? `what runs on ${card.ref} ${services.join()}` : null, {
    read: async () => {
      const found: Record<string, string[]> = {};
      for (const { name, envs } of (await Promise.all(services.map(app))).flat())
        for (const e of envs) for (const d of e.data?.branches ?? []) if (d.kind === "postgres" && d.ref === card.ref && d.branch) (found[d.branch] ??= []).push(`${name}'s ${e.name}`);
      return found;
    },
  }).value;
}
/** Asked when Settings is open, of roll's own records: nothing is woken, and no value is read. */
export function useHolders(branch: Branch) {
  const { card, project, usedBy } = useOpenCard();
  const services = servicesOf(project).sort();
  const linked = branch.parent_id ? [] : usedBy.map(({ id, name }) => ({ id, name }));
  return useKnown<Holders>(`who has ${card.ref}/${branch.id} ${[...services, "", ...linked.map((l) => l.id)].join()}`, {
    read: async () => {
      const [apps, { grids, half }] = await Promise.all([
        Promise.all(services.map(app)),
        project.id ? foldersOf(project.id, callQuiet) : { grids: [], half: false },
      ]);
      return { ...holdersOf(card.ref, branch, linked, apps.flat(), grids), half };
    },
  });
}

/** Deploys them again as they are, so they start with the new one. Answers those that weren't, and why. */
export async function deployAgain(all: readonly At[]) {
  const said = await Promise.allSettled(all.map((a) => appsApi.redeploy(a.id, a.env, { message: "New database password" })));
  return all.flatMap((a, i) => {
    const s = said[i];
    return s.status === "rejected" ? [{ ...a, error: s.reason as unknown }] : [];
  });
}
