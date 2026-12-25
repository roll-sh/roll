import { useState } from "react";
import { appsApi, type Environment, type Service } from "@/lib/apps-api";
import { env as envPath, servicesApi } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { previewsApi } from "@/lib/previews-api";
import { useProjectCan } from "@/lib/project-can";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { useWorkspace } from "@/lib/workspace-store";
import { askCopy, stands, useSeen, type Told } from "../../workspace/environment-copies";
import { anyCode, dataFor, dataKeys, type Guarded, type Rule } from "../../workspace/environments";
import type { Desk } from "./desk";
import { listed } from "./model";
import { envName } from "./words";

type Uses = NonNullable<Service["links"]>[number];
const keyOf = (l: { kind: string; ref: string }) => `${l.kind}:${l.ref}`;
/** What an environment that uses Production's data would get as copies of its own, said before they're made. `asks`: somebody may make them here. */
export function useCopies({ project }: Desk, service: Service, env: Pick<Environment, "name" | "branch">, asks: boolean) {
  const ws = useWorkspace();
  // Without previews here nothing masks a copy, and nothing is said about what's protected.
  const bare = ws.status === "ready" && !!ws.off?.has("repo");
  const rule = useKnown<Rule>(asks && !bare ? `/v1/previews/projects/${encodeURIComponent(project.id)}/settings#copies` : null, {
    // Its other settings can hold values: they aren't kept.
    read: () => previewsApi.settings(project.id).then(({ data, resources, masking, empty_environments }) => ({ data, resources, masking, empty_environments })),
  });
  const some = (links: Service["links"]) => dataFor(asks ? [{ ...service, links }] : [], (key) => ws.inventory.get(key)?.name, bare ? null : rule.value);
  const { guarded } = some(service.links);
  // An environment's apps share one copy, so another of them may have made it.
  const there = useKnown<string[]>(asks ? `${envPath(service.id, env.name)}#shared` : null, {
    read: async () => {
      const keys = dataKeys([service]);
      const others = (await servicesApi.services(project.id)).filter((a) => a.id !== service.id && a.environments.some((e) => e.name === env.name) && [...dataKeys([a])].some((k) => keys.has(k)));
      const theirs = await Promise.all(others.map((a) => callQuiet<Environment>(envPath(a.id, env.name))));
      return theirs.flatMap((e) => e.data?.branches.map(keyOf) ?? []);
    },
  });
  const [told, setTold] = useState<Readonly<Record<string, Told | undefined>>>({});
  const now: Told = { name: envName(env.name), branch: anyCode([service]) ? (env.branch ?? "") : "", apps: [service.name] };
  const has = (key: string) => !!there.value?.includes(key);
  const whole = (g: Guarded) => g.may && !has(g.key) && stands(told[g.key], now);
  const full = guarded.filter(whole);
  /** It isn't known yet what a yes means. */
  const looking = asks && ((!bare && !rule.value && !rule.error) || (!there.value && !there.error));
  const gets = (l: Uses) => {
    if (has(keyOf(l))) return `the one ${now.name} has already`;
    const { guarded: [g], copied: [c], left } = some([l]);
    if (g) return whole(g) ? `everything in it, ${g.masked ? "with what looks like people's data masked" : "unmasked"}` : g.may ? "empty, because it's protected" : "empty. It's protected, and you may not open it";
    if (c?.how === "masked") return `everything in it, with what looks like people's data masked${c.kept ? `, except in ${c.kept} column${c.kept > 1 ? "s" : ""}` : ""}`;
    if (c) return c.how === "part" ? "some of its rows, with what looks like people's data masked" : c.how === "empty" ? "empty" : c.how ? "everything in it, unmasked" : "its own. roll couldn't look up what will be in it";
    return left[0]?.rule ? "left out, as in previews" : "left out, because it can't be copied";
  };
  return {
    project,
    now,
    looking,
    /** What one of them would be. Undefined where nobody can make copies here, or it isn't known yet. */
    says: (l: Uses) => (asks && !looking ? `With copies: ${gets(l)}` : undefined),
    /** It's protected, and whoever looks may have all of it copied. */
    asksFor: (l: Uses) => (looking || has(keyOf(l)) ? undefined : guarded.find((g) => g.key === keyOf(l) && g.may)),
    whole,
    choose: (g: Guarded, yes?: Told) => setTold((all) => ({ ...all, [g.key]: yes })),
    make: () => toDo(full.length ? `Copy everything in ${listed(full.map((g) => g.what))} to ${now.name}` : `Give ${now.name} copies`, () => appsApi.putEnvironment(service.id, env.name, { data: "branch", ...(full.length > 0 && { copies: full.map((g) => g.key) }) })),
  };
}
type Copies = ReturnType<typeof useCopies>;

/** Everything in a protected one, or nothing: asked before it's copied. */
export function WholeCopy({ of: { project, now, whole, choose }, it, busy }: { of: Copies; it: Guarded; busy: boolean }) {
  const seen = useSeen(project);
  const { said } = useProjectCan(project);
  const of = { ...it, elsewhere: said?.resources[it.key]?.members === false };
  return (
    <button type="button" className="an-link" disabled={busy} onClick={async () => (whole(it) ? choose(it) : (await askCopy(of, now, seen(of))) && choose(it, now))}>
      {whole(it) ? "Start it empty" : "Copy everything in it"}
    </button>
  );
}
