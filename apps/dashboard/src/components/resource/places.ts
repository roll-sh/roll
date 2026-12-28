import type { Can, CardKind, Place } from "./page";
import { places as bucket } from "./bucket/places";
import { places as ci } from "./ci/places";
import { places as mcp_upstream } from "./mcp_upstream/places";
import { places as nosql } from "./nosql/places";
import { places as postgres } from "./postgres/places";
import { places as queue } from "./queue/places";
import { places as redis } from "./redis/places";
import { places as repo } from "./repo/places";
import { places as search } from "./search/places";
import { places as secrets } from "./secrets/places";
import { places as serverless } from "./serverless/places";
import { places as service } from "./service/places";
import { places as stream } from "./stream/places";
import { places as tasks } from "./tasks/places";

/** Settings are as wide in every kind. */
const settings = { column: 984 };
const kinds: Partial<Record<CardKind, readonly Place[]>> = { bucket, ci, mcp_upstream, mysql: serverless, nosql, postgres, queue, redis, repo, search, secrets, service, sqlite: serverless, stream, tasks };
/** The places of every kind that has a page, for ⌘K to find without opening one. */
const all = Object.fromEntries(Object.entries(kinds).map(([kind, places]) => [kind, places.map((p) => (p.id === "settings" ? { ...settings, ...p } : p))])) as typeof kinds;
/** With `can`, the ones this person may open. */
export const placesOf = (kind: CardKind, can?: Can): readonly Place[] => (all[kind] ?? []).filter((p) => !p.needs || !can || can[p.needs]);
