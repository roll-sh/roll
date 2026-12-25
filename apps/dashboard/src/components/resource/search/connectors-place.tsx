import { useCallback, useEffect, useMemo, useState } from "react";
import { ChevronRight, Pause, Plus } from "lucide-react";
import { esJson, searchApi } from "@/lib/search-api";
import { useWorkspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import { Button, Lost, Say } from "../states";
import { NewConnector } from "./connector-new";
import { OneConnector } from "./connector-one";
import { bare, fromOf, linked, running, stateOf, type Connector, type Job } from "./connectors";
import { useSearch, why } from "./data";
import "../nosql/tables.css";
import "./ask.css";
import "./models.css";
import "./tools.css";
import "./pipelines.css";
import "./connectors.css";

export type Row = { connector: Connector; /** Its newest. */ job?: Job };
const READS_AGAIN = 5000;

/** What fills indexes from somewhere else and keeps them up to date: each, one of them, and a new one. */
export default function Connectors() {
  const { cluster: c, can, write, parentOf } = useSearch();
  const { asked, go } = usePageAddress();
  const { inventory } = useWorkspace();
  const [rows, set] = useState<Row[]>();
  const [wrong, say] = useState("");
  // Elastic's own routes are an admin's. What reads roll's Postgres has routes that go by what somebody may do.
  const all = can.manage;
  const read = useCallback(async () => {
    if (!all) return set((await searchApi.postgresLinks(c.id)).connectors.map((l) => ({ connector: linked(l) })));
    const [list, jobs] = await Promise.all([esJson<{ results: Connector[] }>(c.id, "GET", "/_connector?size=1000"), esJson<{ results: (Job & { connector: { id: string } })[] }>(c.id, "GET", "/_connector/_sync_job?size=1000")]);
    const newest = new Map<string, Job>();
    for (const j of jobs.results) if (!newest.has(j.connector.id)) newest.set(j.connector.id, j);
    set(list.results.map((l) => ({ connector: bare(l), job: newest.get(l.id) })));
  }, [c.id, all]);
  const again = useCallback(() => {
    say("");
    read().catch((e) => say(why(e)));
  }, [read]);
  useEffect(again, [again]);
  // While one reads, so what it has so far moves.
  const busy = rows?.some((r) => running(r.job)) || c.status.connectors?.some((l) => l.state === "copying" || l.state === "syncing");
  useEffect(() => {
    if (!busy) return;
    const t = setInterval(() => document.hidden || void read().catch(() => {}), READS_AGAIN);
    return () => clearInterval(t);
  }, [busy, read]);

  const named = useCallback((kind: string, id: string) => inventory.get(`${kind}:${id}`)?.name ?? id, [inventory]);
  const live = useMemo(() => new Map(c.status.connectors?.map((l) => [l.connector, l])), [c.status.connectors]);
  if (!rows) return wrong ? <Say title="Couldn't read the connectors" action={<Button onClick={again}>Try again</Button>}>{wrong}</Say> : null;
  const id = asked.connector;
  const one = rows.find((r) => r.connector.id === id);
  if (one) return <OneConnector key={id} {...one} live={live.get(id!)} named={named} again={read} gone={() => go({ connector: null }, true)} />;
  if (asked.make && can.change)
    return (
      <NewConnector
        kind={asked.make}
        choose={(make) => go({ make })}
        all={rows.map((r) => r.connector)}
        made={async (id) => {
          await read();
          go({ make: null, connector: id }, true);
        }}
        own={() => write('PUT /_connector/my-database\n{\n  "index_name": "my-database",\n  "service_type": "mysql",\n  "name": "My database",\n  "is_native": false\n}')}
      />
    );
  return (
    <>
      {id && <Lost clear={() => go({ connector: null }, true)}>{`There's no connector called ${id} here.`}</Lost>}
      <div className="ns-rowsof">
        <div className="se-models se-feeds">
          <div>
            <header>
              <p>
                A connector fills an index from somewhere else and keeps it up to date.
                {!all && " Those that read a stream, a website or a database outside roll are shown to admins."}
              </p>
              {can.change && (
                <Button data-main onClick={() => go({ make: "connector" })}>
                  <Plus />
                  New connector
                </Button>
              )}
            </header>
            {rows.length ? (
              <ul>
                {rows.map(({ connector: f, job }) => {
                  const is = stateOf(f, job, live.get(f.id));
                  return (
                    <li key={f.id}>
                      <button onClick={() => go({ connector: f.id })}>
                        <span>
                          <strong title={f.name || f.id}>{f.name || f.id}</strong>
                          <small title={fromOf(f, named)}>{fromOf(f, named)}</small>
                        </span>
                        <span title={f.index_name}>{f.index_name ? `Into ${f.index_name}` : "Into no index yet"}</span>
                        <span data-bad={is.bad} data-busy={is.busy} data-off={is.off}>
                          {is.off && <Pause />}
                          {is.says}
                        </span>
                        <ChevronRight />
                      </button>
                    </li>
                  );
                })}
              </ul>
            ) : (
              <p>None yet.</p>
            )}
            {rows.length > 0 && parentOf(c) && <p>{`On a branch, connectors that came with it don't read until they're given their settings again, so nothing is read twice.`}</p>}
          </div>
        </div>
      </div>
    </>
  );
}
