import type { ResourceKind, WorkspaceProject } from "./workspace-api";
import { KIND_PRODUCT, type ResourceView } from "./workspace-resources";
import { productName } from "./access-approvals";

/** Something a question about access can be asked of: its product and id as rules name them, and what a person calls it. */
export interface Thing {
  product: string;
  id: string;
  name: string;
  /** Its card's kind; a project and a project's secrets have none. */
  kind?: ResourceKind;
  /** The projects it's in, to tell two of the same name apart. */
  where?: string;
}

/** What it is, beside its name: "Postgres in shop". */
export const thingKind = (t: Thing) => `${t.product === "workspace" ? "Project" : productName(t.product)}${t.where ? ` in ${t.where}` : ""}`;

/** Everything this person sees that access can be asked about, by name. */
export function thingsOf(views: Iterable<ResourceView>, projects: WorkspaceProject[], products: string[]): Thing[] {
  const where = new Map<string, string[]>();
  for (const p of projects) for (const r of p.resources) where.set(`${r.kind}:${r.ref}`, [...(where.get(`${r.kind}:${r.ref}`) ?? []), p.name]);
  // A repository's CI goes by its name on GitHub, which access knows nothing of.
  const out: Thing[] = [...views].filter((v) => v.kind !== "ci").map((v) => ({ product: KIND_PRODUCT[v.kind], id: v.ref, name: v.name, kind: v.kind, where: where.get(`${v.kind}:${v.ref}`)?.join(", ") }));
  for (const p of projects) out.push({ product: "workspace", id: p.id, name: p.name }, { product: "secrets", id: p.id, name: p.name });
  return out.filter((t) => products.includes(t.product)).sort((a, b) => a.name.localeCompare(b.name) || thingKind(a).localeCompare(thingKind(b)));
}

/** The ones a search finds: by name, or by the start of an id. */
export function findThings(things: Thing[], typed: string): Thing[] {
  const t = typed.trim().toLowerCase();
  return t ? things.filter((x) => x.name.toLowerCase().includes(t) || x.id.toLowerCase().startsWith(t)) : things;
}

/**
 * What the question is about, from the kind picked ("" for any) and what's typed: the one thing of
 * that name or id, else the text as an id of that kind; nothing typed is the whole of the kind.
 */
export function askedAbout(things: Thing[], product: string, typed: string): { product: string; resource?: string } | { problem: string } | null {
  const t = typed.trim();
  if (!t) return product ? { product } : null;
  const among = product ? things.filter((x) => x.product === product) : things;
  const ids = among.filter((x) => x.id === t);
  const hits = ids.length ? ids : among.filter((x) => x.name.toLowerCase() === t.toLowerCase());
  if (hits.length === 1) return { product: hits[0].product, resource: hits[0].id };
  if (hits.length > 1) return { problem: `${hits.length} things are called ${t}: pick one from the list` };
  if (product) return { product, resource: t };
  if (findThings(things, t).length) return { problem: "Pick one from the list" };
  return { problem: `Nothing you can see is called ${t}. If it's an id, say what kind of thing it is` };
}
