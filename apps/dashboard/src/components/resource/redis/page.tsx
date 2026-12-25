import { useMemo, type ReactNode } from "react";
import { GitBranch, Moon, Power } from "lucide-react";
import { asksFor, usePageAddress } from "../address";
import { ResourcePage } from "../head";
import { Outline } from "../outline";
import type { Action, KindPage, PageProps } from "../page";
import { Gone, Heard, Lost } from "../states";
import { Connect } from "./connect";
import { Console } from "./console-place";
import { addressOf, awake, databaseAhead, lookOf, markOf, RedisHere, useActions, useDatabases } from "./data";
import { Keys } from "./keys-place";
import { Overview } from "./overview";
import { Past } from "./past-place";
import { Settings } from "./settings-place";
import { Slow } from "./slow-place";
import "../postgres/postgres.css";
import "./redis.css";

function Page({ card, can }: PageProps) {
  const heard = useDatabases();
  const { asked, go } = usePageAddress();
  const redis = useActions(card.ref, heard.value, heard.again, can);
  const db = redis?.db;

  const actions: Action[] = useMemo(() => {
    if (!redis) return [];
    const { db, doing } = redis;
    const busy = !!doing[db.id]?.says;
    return [
      { id: "branch", name: "New branch", icon: GitBranch, letter: "b", needs: "change", run: () => (go({ place: "past" }), redis.setDraft({})) },
      ...(busy ? [] : [awake(db) ? ({ id: "sleep", name: `Put ${db.name} to sleep`, icon: Moon, needs: "change", run: () => void redis.sleep(db) } as const) : { id: "wake", name: `Wake ${db.name}`, icon: Power, run: () => void redis.wake(db) }]),
    ];
  }, [redis, go]);

  const over = (place: ReactNode) => (
    <Heard of={heard} what="this database" waiting={<Outline />}>
      {() => (redis ? place : <Gone />)}
    </Heard>
  );
  const now = db && redis.doing[db.id];
  return (
    <RedisHere value={redis}>
      <ResourcePage
        name={redis?.root.name}
        sub={redis ? (redis.all.length > 1 ? `Redis · ${redis.all.length - 1 === 1 ? "1 branch" : `${redis.all.length - 1} branches`}` : "Redis") : undefined}
        where={db && addressOf(db)}
        state={db && (now?.says ?? lookOf(db).says)}
        tone={db && (now?.says ? "busy" : lookOf(db).tone)}
        environment={db && markOf(db)}
        actions={actions}
        main={redis && <Connect />}
        notice={
          asked.branch && redis && !asksFor(asked)(redis.db) && <Lost clear={() => go({ branch: null }, true)}>{`This database has no such branch. This is ${redis.root.name}.`}</Lost>
        }
        places={{ overview: over(<Overview />), keys: over(<Keys />), console: over(<Console />), slow: over(<Slow />), past: over(<Past />), settings: over(<Settings />) }}
      />
    </RedisHere>
  );
}

export default { Page, before: databaseAhead } satisfies KindPage;
