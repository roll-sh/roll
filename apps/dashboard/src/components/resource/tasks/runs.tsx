import { useState } from "react";
import { usePageAddress } from "../address";
import { Button, Heard } from "../states";
import { over, read, usePages, useRuns, useTasks, type Run } from "./data";
import { To } from "./overview";
import { Choose, Chip, Find } from "./pick";
import { lasted, said, startOf, tookOf, waitsFor, when } from "./words";

const kinds: readonly (readonly [string, string])[] = [
  ["", "All"],
  ["failed", "Failed"],
  ["running", "Running"],
  ["waiting", "Waiting"],
  ["queued", "Queued"],
  ["completed", "Done"],
  ["canceled", "Canceled"],
];

/** One run, in a list: whose it is, what began it, how it went. */
export function RunRow({ run, slim }: { run: Run; /** The list is one function's. */ slim?: boolean }) {
  const { asked } = usePageAddress();
  const took = tookOf(run);
  return (
    <li>
      <To className="tk-run" change={{ place: "runs", item: run.id }} aria-current={asked.item === run.id || undefined}>
        <i data-is={run.status} />
        <strong className={slim ? "tk-mono" : undefined}>{slim ? run.id : run.fn}</strong>
        <span data-bad={run.status === "failed" ? "" : undefined}>{run.status === "completed" ? "" : run.status === "waiting" && run.waits.length ? `Waits ${waitsFor(run.waits[0])}` : said[run.status]}</span>
        <span>{over(run) && took !== undefined ? lasted(took) : ""}</span>
        <time>{when(run.at)}</time>
      </To>
    </li>
  );
}
/** The end of a list that goes on. */
export function Older({ ask, says }: { ask?: () => Promise<void>; says?: string }) {
  const { act } = useTasks();
  const [busy, set] = useState(false);
  if (!ask) return says ? <p className="tk-quiet tk-end">{says}</p> : null;
  return (
    <div className="tk-end">
      <Button
        disabled={busy}
        onClick={() => {
          set(true);
          void act("older", "Couldn't read older ones", ask).finally(() => set(false));
        }}
      >
        {busy ? "Reading…" : "Show older"}
      </Button>
    </div>
  );
}

export function Runs() {
  const { base, fns } = useTasks();
  const { asked, go } = usePageAddress();
  const [id, find] = useState("");
  const of = { function: asked.of, status: kinds.some(([k]) => k === asked.show) ? asked.show : undefined };
  const first = useRuns(base, of);
  const { list, older } = usePages(`${of.function}/${of.status}`, first, (cursor) => read.runs(base, { ...of, cursor, limit: 50 }));
  const words = kinds.find(([k]) => k === of.status)?.[1].toLowerCase();
  return (
    <div className="tk">
      <div className="tk-top">
        <div className="tk-filters">
          {kinds.map(([k, name]) => (
            <button key={k} className="rp-place" aria-pressed={k === (of.status ?? "")} onClick={() => go({ show: k || null, item: null })}>
              {name}
            </button>
          ))}
        </div>
        <div className="tk-filters">
          {asked.of ? <Chip clear={() => go({ of: null, item: null })}>{asked.of}</Chip> : fns.length > 1 && <Choose items={fns.map((f) => ({ id: f.id, says: startOf(f) }))} label="Every function" what="functions" pick={(of) => go({ of, item: null })} />}
          <Find value={id} set={find} label="Open a run by its id" onEnter={() => id.trim() && go({ item: id.trim().startsWith("run_") ? id.trim() : `run_${id.trim()}` })} />
        </div>
      </div>
      <Heard of={first} what="its runs">
        {() =>
          list.length ? (
            <>
              <ul className="tk-runs">
                {list.map((r) => (
                  <RunRow key={r.id} run={r} slim={!!asked.of} />
                ))}
              </ul>
              <Older ask={older} says="Runs are kept for a while after they end, usually 7 days." />
            </>
          ) : (
            <p className="tk-quiet tk-none">{words ? `No run is ${words} now.`.replace("is failed now", "failed").replace("is done now", "is done yet").replace("is canceled now", "was canceled") : "Nothing ran yet, or it's too long ago to be kept."}</p>
          )
        }
      </Heard>
    </div>
  );
}
