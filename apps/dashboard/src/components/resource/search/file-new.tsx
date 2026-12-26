import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react";
import { FileUp } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { indexNameFrom, indexNameProblem } from "@/lib/search-import";
import { Pick } from "../settings";
import { Button } from "../states";
import { useSearch, why } from "./data";
import { apartBy, forgetJob, lookInto, sawJob, startJob, stopJob, useJob, whyRefused, type Job, type Picked } from "./file";
import { Line } from "./snapshot-new";
// First: of a form, what the next two say holds.
import "./connectors.css";
import "./ask.css";
import "./models.css";
import "./filling.css";

const CALLED = { csv: "CSV", json: "JSON", ndjson: "one document on each line" };
const many = (n: number, one: string, more = `${one}s`) => `${formatCount(n)} ${n === 1 ? one : more}`;
const text = (v: unknown) => (v === undefined || v === null ? "" : typeof v === "object" ? ("rawJSON" in v ? String(v.rawJSON) : JSON.stringify(v)) : String(v));

/** A few rows of something, as they are. */
export function Peek({ columns, rows }: { columns: readonly { name: string; is?: string }[]; rows: readonly (readonly unknown[])[] }) {
  return (
    <div className="se-peek" tabIndex={0} role="region" aria-label="The first of them">
      <table>
        <thead>
          <tr>
            {columns.map((c) => (
              <th key={c.name} scope="col">
                {c.name}
                {c.is && <small>{c.is}</small>}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((r, i) => (
            <tr key={i}>
              {r.map((v, at) => (
                <td key={at} title={text(v)} data-number={typeof v === "number" || undefined}>
                  {text(v)}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
export const Far = ({ part, label }: { part: number | undefined; label: string }) => (
  <span className="se-far" role="progressbar" aria-label={label} aria-valuemin={0} aria-valuemax={100} aria-valuenow={part === undefined ? undefined : Math.round(part * 100)}>
    <i style={{ transform: `scaleX(${part ?? 0})` }} />
  </span>
);

/** A file from somebody's computer, read by the browser and sent into an index. */
export function FromFile({ taken, open }: { taken: readonly string[]; open: (index: string) => void }) {
  const { cluster: c } = useSearch();
  const job = useJob(c.id);
  return (
    <div className="se-feed">
      <div>{job ? <Under job={job} open={open} /> : <Choose taken={taken} />}</div>
    </div>
  );
}

function Choose({ taken }: { taken: readonly string[] }) {
  const { cluster: c, can } = useSearch();
  const [picked, set] = useState<Picked>();
  const [name, type] = useState("");
  const [by, tell] = useState("");
  const [over, hold] = useState(false);
  const [busy, read] = useState(false);
  const [wrong, say] = useState("");
  const turn = useRef(0);
  const said = useId();
  const take = async (file: File | undefined) => {
    if (!file) return;
    const mine = ++turn.current;
    say("");
    read(true);
    try {
      const p = await lookInto(file);
      if (mine !== turn.current) return;
      set(p);
      type(indexNameFrom(file.name));
      tell(apartBy(p));
    } catch (e) {
      if (mine !== turn.current) return;
      set(undefined);
      say(why(e));
    }
    read(false);
  };
  const index = name.trim();
  const there = taken.includes(index);
  const send = (e: FormEvent) => {
    e.preventDefault();
    if (!picked) return;
    const not = index ? indexNameProblem(index) : "The index needs a name.";
    if (not) return say(not);
    // The server takes a document with such a field for one that deletes.
    const word = !can.manage && picked.columns.find((k) => k.name === "delete" || k.name === "script")?.name;
    if (word) return say(`Its documents have a field called ${word}, which only an admin can bring in.`);
    void startJob(c, picked, index, by, !there);
  };
  return (
    <>
      <header>
        <div>
          <h2>From a file</h2>
          <p>CSV, JSON, or NDJSON with one document on each line. You see what&apos;s in it before anything is sent.</p>
        </div>
      </header>
      <label
        className="se-drop"
        data-over={over || undefined}
        data-has={picked ? "" : undefined}
        onDragOver={(e) => (e.preventDefault(), hold(true))}
        onDragLeave={() => hold(false)}
        onDrop={(e) => {
          e.preventDefault();
          hold(false);
          void take(e.dataTransfer.files[0]);
        }}
      >
        <FileUp />
        {picked ? (
          <>
            <strong>{picked.file.name}</strong>
            <span>{`${formatBytes(picked.file.size)}, ${CALLED[picked.format]}, ${many(picked.columns.length, "field")}`}</span>
            <u>Choose another</u>
          </>
        ) : (
          <strong>{busy ? "Looking into it" : "Drop a file here, or choose one"}</strong>
        )}
        <input type="file" accept=".json,.ndjson,.jsonl,.csv,.tsv,.txt,.log,application/json,text/csv" onChange={(e) => (void take(e.target.files?.[0]), (e.target.value = ""))} />
      </label>
      {!picked && wrong && <p role="alert">{wrong}</p>}
      {picked && (
        <form className="se-apps se-model" onSubmit={send}>
          <Peek columns={picked.columns} rows={picked.first.map((d) => picked.columns.map((k) => d[k.name]))} />
          {picked.odds > 0 && <p data-bad="">{`${many(picked.odds, picked.format === "json" ? "thing" : "line")} at its beginning ${picked.odds === 1 ? "isn't a document and is" : "aren't documents and are"} left out.`}</p>}
          <label>
            Into the index
            <input className="ls-text" value={name} spellCheck={false} autoCapitalize="none" autoComplete="off" aria-invalid={!!wrong} aria-describedby={wrong ? said : undefined} onChange={(e) => (type(e.target.value), say(""))} />
            <small>{there ? "It's there already, so these are added to what it holds." : "It's a new one. Each field gets its type from what the file holds."}</small>
          </label>
          <Line name="Told apart by">
            <Pick label="The field that tells documents apart" value={by} options={[["", "Nothing"], ...picked.columns.map((k) => [k.name, k.name] as const)]} onChange={tell} />
          </Line>
          <p>{by ? `Bring the file in again, and each document replaces the one with the same ${by}.` : "Each gets an id of its own. Bring the file in again, and everything is there twice."}</p>
          {wrong && (
            <p role="alert" id={said}>
              {wrong}
            </p>
          )}
          <div>
            <Button type="submit" data-main>
              Bring it in
            </Button>
          </div>
        </form>
      )}
    </>
  );
}

function Under({ job: j, open }: { job: Job; open: (index: string) => void }) {
  const { cluster: c } = useSearch();
  const there = j.sent - j.failed;
  const line = j.json ? "Element" : "Line";
  const running = j.state === "running";
  const head = useRef<HTMLHeadingElement>(null);
  useEffect(() => head.current?.focus(), []);
  useEffect(() => {
    if (!running && !j.seen) sawJob(c.id, j);
  }, [c.id, j, running]);
  const says: ReactNode = running
    ? `${many(there, "document")} so far, ${formatBytes(j.read)} of ${formatBytes(j.size)} read`
    : j.state === "done"
      ? there
        ? `${many(there, "document")} came in.`
        : "Nothing came in."
      : `Stopped. ${many(there, "document")} came in before.`;
  return (
    <>
      <header>
        <div>
          <h2 ref={head} tabIndex={-1}>
            {`${j.file} into ${j.index}`}
          </h2>
          <p role="status">{says}</p>
        </div>
        {running && (
          <div>
            <Button onClick={() => stopJob(c.id)}>Stop</Button>
          </div>
        )}
      </header>
      {running && <Far part={j.size ? j.read / j.size : undefined} label="How far it is" />}
      {running && <p>It goes on while you work elsewhere in roll. Closing this tab stops it.</p>}
      {j.wrong && <p role="alert">{why(new Error(j.wrong))}</p>}
      {j.state === "stopped" && there > 0 && <p>{j.by ? `Bring it in again, and what's there already is replaced by its ${j.by}.` : "Bringing it in again would add these once more. Delete the index first, or choose a field that tells documents apart."}</p>}
      {j.failed > 0 && (
        <section className="se-refused">
          <h3>{`${many(j.failed, "document was", "documents were")} refused`}</h3>
          <ul>
            {j.refused.map((r) => (
              <li key={r.doc}>
                <span>{`Document ${formatCount(r.doc)}`}</span>
                <span>{why(new Error(whyRefused(r.reason)))}</span>
              </li>
            ))}
          </ul>
        </section>
      )}
      {j.odds > 0 && (
        <section className="se-refused">
          <h3>{`${many(j.odds, j.json ? "thing in it isn't a document" : "line isn't a document", j.json ? "things in it aren't documents" : "lines aren't documents")}`}</h3>
          <ul>
            {j.odd.map((r) => (
              <li key={r.at}>
                <span>{`${line} ${formatCount(r.at)}`}</span>
                <span>{/valid JSON|in JSON|JSON\.parse/.test(r.message) ? "It isn't valid JSON" : why(new Error(r.message))}</span>
              </li>
            ))}
          </ul>
        </section>
      )}
      {!running && (
        <div className="se-does">
          {there > 0 && (
            <Button data-main onClick={() => (forgetJob(c.id), open(j.index))}>
              {`Open ${j.index}`}
            </Button>
          )}
          <Button onClick={() => forgetJob(c.id)}>Another file</Button>
        </div>
      )}
    </>
  );
}
