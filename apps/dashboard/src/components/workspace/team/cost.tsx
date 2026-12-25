import { useEffect, useMemo, useState } from "react";
import { Link } from "@/components/link";
import { Connecting } from "@/components/loading";
import type { Reach } from "@/lib/access-api";
import { setKnown } from "@/lib/known";
import { ApiError, call, callQuiet } from "@/lib/roll-api";
import type { Grid } from "@/lib/secrets-api";
import { everyFolder } from "@/lib/secrets-folders";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { KIND_PRODUCT } from "@/lib/workspace-resources";
import { searchOf } from "../../resource/address";
import { idOf } from "../../resource/secrets/data";
import { envName } from "../../resource/service/words";
import type { Person } from "./people";
import { list } from "./words";

/** Kinds with a mark of their own that shuts developers out, whatever environment they serve (roll-auth's `roles::rules`). */
const LISTS: { [K in ResourceKind]?: string } = { redis: "/v1/redis/databases", search: "/v1/search/clusters", nosql: "/v1/nosql/databases", tasks: "/v1/tasks/servers" };
const one = (kind: ResourceKind, ref: string) => `${LISTS[kind]}/${encodeURIComponent(ref)}`;
/** What a value linked to one hands out that it takes more than looking to read (rolld's link providers). An address isn't one. */
const OPENS: { [K in ResourceKind]?: string[] } = { redis: ["url", "password", "rest_token"], nosql: ["password", "http_token"] };
/** One password for everybody, which protecting it leaves as it is. */
const SHARED: readonly ResourceKind[] = ["redis", "nosql"];

export type Marked = { key: string; kind: ResourceKind; ref: string; name: string };
type Branch = { id: string; name: string; protected: boolean; parent_id?: string | null; parent?: string };
/** What changes for those who are here already, once it's protected. */
export type Loses = {
  /** Who works with it today and won't. */
  people: string[];
  /** How many keys to roll can't change it any more either, and how many of them are theirs. */
  keys: number;
  theirs: number;
  /** Values that stop filling in: each is read at the rights of whoever linked it (docs/secrets.md, "Who links a resource"). */
  values: { path: string; key: string; environments: string[] }[];
};

/** Read off rolld's own answer: whoever is let in only while it isn't protected is out once it is. */
export function losesOf({ kind, ref }: Pick<Marked, "kind" | "ref">, reach: Reach, grids: readonly Grid[], people: readonly Person[]): Loses {
  const out = new Map(
    reach.lines.filter((l) => l.kind === "person" && l.user && l.rule?.unprotected && !people.some((p) => p.user === l.user && manages(p.ways[0].role))).map((l) => [l.user!, l.handle ?? "somebody"]),
  );
  const keys = reach.lines.filter((l) => l.kind !== "person" && (l.user ? out.has(l.user) : l.rule?.unprotected));
  const goes = (who?: string) => !!who && (out.has(who) || keys.some((k) => `token:${k.id}` === who));
  const values: Loses["values"] = [];
  for (const { path, rows } of grids) {
    // What an app linked itself, it reads without them (docs/apps/links-in-secrets.md, "What a deploy may leave out").
    if (path.startsWith("/services/")) continue;
    for (const { key, cells } of rows) {
      const environments = Object.entries(cells).flatMap(([env, cell]) => {
        const link = cell?.source === "own" ? cell.link : undefined;
        const opens = link && link.kind === kind && link.ref === ref && (link.mode === "dynamic" || (link.mode === "live" && OPENS[kind]?.includes(link.field)));
        return opens && goes(cell?.updated_by) ? [env] : [];
      });
      if (environments.length) values.push({ path, key, environments });
    }
  }
  return { people: [...out.values()], keys: keys.length, theirs: keys.filter((k) => k.user).length, values };
}

const none = <T,>(e: unknown): T[] => {
  if (e instanceof ApiError && e.status === 404) return [];
  throw e;
};
/** Marks each of them until one isn't taken. `went`: those that are marked now. `why`: what stopped it. */
export async function mark(kind: ResourceKind, ids: readonly string[], to: boolean): Promise<{ went: string[]; why?: string }> {
  const went: string[] = [];
  let why: string | undefined;
  try {
    for (const id of ids) {
      await call("PATCH", one(kind, id), { protected: to });
      went.push(id);
    }
  } catch (e) {
    const says = e instanceof Error ? e.message : String(e);
    why = says.charAt(0).toUpperCase() + says.slice(1);
  }
  // Its own page, should it be drawn behind this.
  for (const id of went) setKnown<object>(one(kind, id), (b) => ({ ...b, protected: to }));
  setKnown<Branch[]>(LISTS[kind]!, (all) => all.map((b) => (went.includes(b.id) ? { ...b, protected: to } : b)));
  return { went, why };
}

export type Cost = { heard?: Loses & { branches: { id: string; name: string }[] }; failed: boolean; again: () => void };
/** What protecting it costs. Asked once for each `card`: who's in may be heard again while the question stands there. */
export function useCost(card: Pick<Marked, "kind" | "ref"> | undefined, project: WorkspaceProject, people?: readonly Person[]): Cost {
  const [now, setNow] = useState<{ reach: Reach; grids: readonly Grid[]; branches: { id: string; name: string }[] } | "failed">();
  const [round, setRound] = useState(0);
  const { kind, ref } = card ?? {};
  useEffect(() => {
    if (!kind || !ref) return;
    let gone = false;
    setNow(undefined);
    Promise.all([
      callQuiet<Reach>(`/v1/access/reach?${new URLSearchParams({ product: KIND_PRODUCT[kind], resource: ref, action: "reveal", limit: "500" })}`),
      project.id ? everyFolder(project.id, callQuiet).catch(none<Grid>) : [],
      callQuiet<Branch[]>(LISTS[kind]!),
    ]).then(
      ([reach, grids, all]) => !gone && setNow({ reach, grids, branches: all.filter((b) => (b.parent_id ?? b.parent) === ref && !b.protected) }),
      () => !gone && setNow("failed"),
    );
    return () => void (gone = true);
  }, [kind, ref, project.id, round]);
  const heard = useMemo(() => (kind && ref && now && now !== "failed" && people ? { ...losesOf({ kind, ref }, now.reach, now.grids, people), branches: now.branches } : undefined), [now, people, kind, ref]);
  return { heard, failed: now === "failed", again: () => setRound(round + 1) };
}

/** What stops, in a line each and only where there is something, and its branches to take along. */
export function CostOf({ cost: { heard, failed, again }, kind, project, called = envName, first, else: other, too, take }: { cost: Cost; kind: ResourceKind; project: string; called?: (slug: string) => string; /** Above them. */ first?: string; /** Said where nobody loses it. */ else?: string; too: boolean; take: (too: boolean) => void }) {
  if (failed)
    return (
      <div className="tw-cost">
        {first && <p>{first}</p>}
        <p>
          Couldn&apos;t read who uses it now.{" "}
          <button type="button" className="tw-link" onClick={again}>
            Try again
          </button>
        </p>
      </div>
    );
  if (!heard)
    return (
      <div className="tw-cost">
        {first && <p>{first}</p>}
        <Connecting shape="lines" rows={2} label="Looking at who uses it" />
      </div>
    );
  const { people, keys, theirs, values, branches } = heard;
  const some = keys === 1 ? "key" : "keys";
  const cant = `can't change it${kind === "tasks" ? "" : " or get its password"} any more`;
  const named = values.length > 3 ? values.slice(0, 2) : values;
  const at = (item?: string) => `/dashboard/projects/${encodeURIComponent(project)}${searchOf({ card: "secrets", item })}`;
  return (
    <>
      <div className="tw-cost">
        {first && <p>{first}</p>}
        {people.length > 0 ? (
          <p>
            {list(people)} {cant}{keys > 0 && `, and neither can ${keys} ${theirs === keys ? "of their keys" : some}`}.{SHARED.includes(kind) && " A password they know works until you make a new one."}
          </p>
        ) : (
          (keys > 0 || other) && <p>{[keys > 0 && `${keys} ${some} ${cant}.`, other].filter(Boolean).join(" ")}</p>
        )}
        {values.length > 0 && (
          <p>
            {named.map((v, i) => (
              <span key={v.path + v.key}>
                {i > 0 && (i === values.length - 1 ? " and " : ", ")}
                <Link href={at(idOf(v.path, v.key))}>{v.key}</Link> in {list(v.environments.map(called))}
              </span>
            ))}
            {values.length > named.length && ` and ${values.length - named.length} more`} {values.length === 1 ? "stops" : "stop"} filling in, so the next deploy fails. Link {values.length === 1 ? "it" : "them"} again yourself in Secrets.
          </p>
        )}
      </div>
      {branches.length > 0 && (
        <label className="tw-along">
          <input type="checkbox" checked={too} onChange={(e) => take(e.target.checked)} />
          <span>
            Protect {list(branches.map((b) => b.name))} too. {branches.length > 1 ? "These branches hold copies of it and stay" : "This branch holds a copy of it and stays"} open otherwise.
          </span>
        </label>
      )}
    </>
  );
}
/** What every one of these questions says first. */
export const onlyAdmins = (kind: ResourceKind) => (kind === "tasks" ? "Only admins will change it." : "Only admins will change it or get its password.");
