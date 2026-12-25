import { useMemo } from "react";
import { useKnown } from "@/lib/known";
import type { NosqlInfo } from "@/lib/nosql-api";
import { DIALECT_LABEL } from "@/lib/nosql-databases";
import { callQuiet, type Health } from "@/lib/roll-api";
import type { ResourceKind } from "@/lib/workspace-api";
import type { Like } from "@/lib/workspace-resources";

/** What of a new one can't be changed once it's made: roll's own choice is made until somebody picks another. */
export type Choice = {
  ask: string;
  key: keyof Like;
  of: readonly { value: string | number; name: string }[];
  is: string | number;
  /** Names that only matter to whoever moves something here; `was` is roll's own. */
  fields?: { say: string; of: readonly { key: keyof Like; name: string; was: string }[] };
};
export type Choices = Partial<Record<ResourceKind, Choice>>;

const queues: Choice = { ask: "New queues are", key: "queue_type", of: [{ value: "classic", name: "Classic" }, { value: "quorum", name: "Quorum" }, { value: "stream", name: "Stream" }], is: "classic" };

/** The choices of the kinds that can be made here. Without the server's answer there's none, and roll's own is made. */
export function useChoices(makes: (kind: ResourceKind) => boolean): Choices {
  const pg = useKnown<Health>(makes("postgres") ? "/v1/health" : null, { read: () => callQuiet("/v1/health") }).value;
  const nosql = useKnown<NosqlInfo>(makes("nosql") ? "/v1/nosql" : null, { read: () => callQuiet("/v1/nosql") }).value;
  return useMemo(
    () => ({
      queue: queues,
      ...(pg && pg.pg_versions.length > 1 && { postgres: { ask: "Version", key: "pg_version", of: [...pg.pg_versions].sort((a, b) => b - a).map((v) => ({ value: v, name: String(v) })), is: pg.default_pg_version } satisfies Choice }),
      ...(nosql && {
        nosql: {
          ask: "Works like",
          key: "dialect",
          of: nosql.dialects.map((d) => ({ value: d, name: DIALECT_LABEL[d] })),
          is: nosql.defaults.dialect,
          fields: {
            say: "Datacenter and rack",
            of: [
              { key: "datacenter", name: "Datacenter", was: nosql.defaults.datacenter },
              { key: "rack", name: "Rack", was: nosql.defaults.rack },
              { key: "cluster_name", name: "Cluster name", was: "Its own name" },
            ],
          },
        } satisfies Choice,
      }),
    }),
    [pg, nosql],
  );
}
