import { useCallback, useEffect, useState } from "react";
import { ChevronRight, Pause, Plus } from "lucide-react";
import { esJson } from "@/lib/search-api";
import { usePageAddress } from "../address";
import { Button, Lost, Say } from "../states";
import { useSearch, why } from "./data";
import { NewWatch } from "./watch-form";
import { OneWatch } from "./watch-one";
import { inOrder, looksFor, looksWhen, tells, watchSays, type Row } from "./watches";
import "../nosql/tables.css";
import "./ask.css";
import "./models.css";
import "./tools.css";
import "./pipelines.css";
import "./connectors.css";
import "./watches.css";

/** What looks by itself and tells somebody: each, one of them, and a new one. */
export default function Watches() {
  const { cluster: c, parentOf } = useSearch();
  const { asked, go } = usePageAddress();
  const [rows, set] = useState<Row[]>();
  const [stopped, stop] = useState(false);
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const [term, find] = useState("");
  const read = useCallback(async () => {
    const [list, is] = await Promise.all([esJson<{ watches: Row[] }>(c.id, "POST", "/_watcher/_query/watches", { size: 1000 }), esJson<{ manually_stopped?: boolean }>(c.id, "GET", "/_watcher/stats").catch(() => null)]);
    set(inOrder(list.watches));
    stop(!!is?.manually_stopped);
  }, [c.id]);
  const again = useCallback(() => {
    say("");
    read().catch((e) => say(why(e)));
  }, [read]);
  useEffect(again, [again]);

  if (!rows) return wrong ? <Say title="Couldn't read the watches" action={<Button onClick={again}>Try again</Button>}>{wrong}</Say> : null;
  const one = rows.find((r) => r._id === asked.watch);
  if (one) return <OneWatch key={one._id} row={one} stopped={stopped} again={read} gone={() => go({ watch: null }, true)} />;
  if (asked.make)
    return (
      <NewWatch
        kind={asked.make}
        choose={(make) => go({ make })}
        others={rows.map((r) => r._id)}
        made={async (watch) => {
          await read();
          go({ make: null, watch }, true);
        }}
      />
    );
  const start = async () => {
    work(true);
    say("");
    try {
      await esJson(c.id, "POST", "/_watcher/_start");
      await read();
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  const has = term.trim().toLowerCase();
  const shown = rows.filter((r) => `${r._id} ${looksFor(r)} ${tells(r.watch).join(" ")}`.toLowerCase().includes(has));
  return (
    <>
      {asked.watch && <Lost clear={() => go({ watch: null }, true)}>{`There's no watch called ${asked.watch} here.`}</Lost>}
      <div className="se-models se-watches">
        <div>
          <header>
            <p>A watch searches again and again, and tells you when it finds what you&apos;re waiting for: too many errors, or nothing new where something should be.</p>
            <Button data-main onClick={() => go({ make: "watch" })}>
              <Plus />
              New watch
            </Button>
          </header>
          {wrong && <p role="alert">{wrong}</p>}
          {stopped && rows.length > 0 && (
            <div className="se-stopped">
              <p>Somebody stopped them all, so none of them looks.</p>
              <Button disabled={busy} onClick={() => void start()}>
                {busy ? "Starting" : "Start them again"}
              </Button>
            </div>
          )}
          {rows.length > 8 && <input className="ls-text" data-words="" aria-label="Find a watch" placeholder="Find a watch by its name or an index" value={term} onChange={(e) => find(e.target.value)} />}
          {shown.length > 0 ? (
            <ul>
              {shown.map((r) => {
                const is = stopped && r.status.state?.active !== false ? { says: "Stopped" } : watchSays(r);
                const told = tells(r.watch);
                return (
                  <li key={r._id}>
                    <button onClick={() => go({ watch: r._id })}>
                      <span>
                        <strong title={r._id}>{r._id}</strong>
                        <small title={looksFor(r)}>{looksFor(r)}</small>
                      </span>
                      <span title={told.join(", ")}>{`${looksWhen(r.watch)}${told.length ? `, tells ${told.join(", ")}` : ""}`}</span>
                      <span data-bad={"bad" in is ? is.bad : undefined}>
                        {(stopped || r.status.state?.active === false) && <Pause />}
                        {is.says}
                      </span>
                      <ChevronRight />
                    </button>
                  </li>
                );
              })}
            </ul>
          ) : (
            <p>{rows.length ? "None is called that." : "None yet."}</p>
          )}
          {parentOf(c) && rows.some((r) => r.status.state?.active === false) && <p>On a branch, watches that came with it are paused and have lost their addresses, so nobody is told twice.</p>}
        </div>
      </div>
    </>
  );
}
