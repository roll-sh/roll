import { useEffect, useMemo, useState } from "react";
import { appsApi, type Service } from "@/lib/apps-api";
import { mainEnvironment } from "@/lib/apps-services";
import type { ResourceView } from "@/lib/workspace-resources";

/** What each of them asks costs two reads, so a canvas full of failures doesn't ask for all. */
const MOST = 6;

/**
 * The keys an app's last deploy went without and failed, by service: its code names them (`.env.example`)
 * and nothing sets them. The list of services doesn't say, so it's asked for those that failed, and
 * again when `seen` changes: somebody may have set one.
 */
export function useUnset(services: readonly Service[] | null, views: ReadonlyMap<string, ResourceView>, seen: unknown): ReadonlyMap<string, readonly string[]> {
  const [known, setKnown] = useState<ReadonlyMap<string, readonly string[]>>(new Map());
  const failed = (services ?? [])
    .filter((s) => views.get("service:" + s.id)?.deployFailed)
    .slice(0, MOST)
    .flatMap((s) => {
      const env = mainEnvironment(s);
      return env?.latest ? [[s.id, env.name, env.latest.id].join("/")] : [];
    })
    .join();
  useEffect(() => {
    if (!failed) return;
    let live = true;
    for (const each of failed.split(",")) {
      const [service, env, deploy] = each.split("/");
      Promise.all([appsApi.deployment(service, env, deploy), appsApi.variables(service, env)]).then(
        ([{ plan }, { vars }]) => {
          const set = new Set(vars.map((v) => v.name));
          if (live) setKnown((was) => new Map(was).set(each, (plan?.variables ?? []).filter((name) => !set.has(name))));
        },
        () => {},
      );
    }
    return () => {
      live = false;
    };
  }, [failed, seen]);
  return useMemo(() => new Map(failed.split(",").flatMap((each) => (known.get(each)?.length ? [["service:" + each.split("/")[0], known.get(each)!] as const] : []))), [failed, known]);
}
