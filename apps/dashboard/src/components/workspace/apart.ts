import { useEffect, useState } from "react";
import { appsApi, type Service } from "@/lib/apps-api";
import { mainEnvironment } from "@/lib/apps-services";
import { CARD_H, CARD_W, GAP_X, type ResourceView } from "@/lib/workspace-resources";
import type { Card } from "./canvas/cards";
import type { May } from "./may";

const stores: ReadonlySet<string> = new Set(["postgres", "redis", "sqlite", "mysql", "nosql"]);
/** What an app calls the address of a database somebody gave it by hand. */
const byHand = /DATABASE|POSTGRES|^PG|SQL|REDIS|VALKEY|CASSANDRA|SCYLLA|LIBSQL|DYNAMO|MONGO|(^|_)DB(_|$)/;

/** The app without a database and the database without an app that stand nearest, where they do stand next to each other. */
function nearest(cards: readonly Card[], edges: readonly (readonly [string, string])[], services: readonly Service[], may: May) {
  const joined = new Set(edges.flat());
  const there = cards.flatMap((c) => (c.type === "placed" && (c.view.state === "online" || c.view.state === "idle") ? [c] : []));
  const lone = there.filter((c) => stores.has(c.view.kind) && !c.view.parent && !joined.has(c.key) && may.lends(c.key));
  let best: { service: Service; app: ResourceView; to: ResourceView; far: number } | undefined;
  for (const app of lone.length ? there : []) {
    const service = app.view.kind === "service" && services.find((s) => s.id === app.view.ref);
    if (!service || !service.links || service.links.some((l) => stores.has(l.kind)) || !may.on(app.key, "write")) continue;
    for (const to of lone) {
      const [x, y] = [Math.abs(app.x - to.x), Math.abs(app.y - to.y)];
      const far = Math.hypot(x, y);
      if (x <= 2 * (CARD_W + GAP_X) && y <= 2 * (CARD_H + GAP_X) && (!best || far < best.far)) best = { service, app: app.view, to: to.view, far };
    }
  }
  return best;
}

/** Whether an app has a database's address by hand, by service and environment: asked once. */
const plain = new Map<string, boolean>();
const kept = (project: string) => `roll.canvas.${project}.apart`;

/**
 * An app and a database beside each other that nothing connects, which looks done and isn't. One pair, once:
 * closed, this project never says it again here.
 */
export function useApart(project: string, on: boolean, cards: readonly Card[], edges: readonly (readonly [string, string])[], services: readonly Service[] | null | undefined, may: May) {
  const [closed, setClosed] = useState(() => {
    try {
      return localStorage.getItem(kept(project)) !== null;
    } catch {
      return false;
    }
  });
  const [, heard] = useState(0);
  const pair = on && !closed && services ? nearest(cards, edges, services, may) : undefined;
  const env = pair && mainEnvironment(pair.service)?.name;
  const of = env && `${pair.service.id}/${env}`;
  useEffect(() => {
    if (!of || plain.has(of)) return;
    const [service, name] = of.split("/");
    appsApi.variables(service, name).then(
      ({ vars }) => {
        plain.set(of, !vars.some((v) => byHand.test(v.name)));
        heard((n) => n + 1);
      },
      () => {},
    );
  }, [of]);
  if (!pair || !of || !plain.get(of)) return;
  return {
    app: pair.app,
    to: pair.to,
    close: () => {
      setClosed(true);
      try {
        localStorage.setItem(kept(project), "closed");
      } catch {
        // Then it's said again on the next visit.
      }
    },
  };
}
