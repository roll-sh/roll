import { useMemo, useRef } from "react";
import { Globe, History, Lock, Trash2 } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { as, Chart, type Follow, type Reading } from "../chart";
import { useDeployMarks } from "../deploys";
import { none, useSpend } from "../numbers";
import { useOpenCard } from "../open";
import { Spend } from "../spend";
import { Failed, Wait } from "../states";
import { UsedBy } from "../used-by";
import { BranchMenu } from "./branches";
import { First } from "./connect";
import { Damaged } from "./damaged";
import { daysAhead, keeps, openness, pathOf, spans, useDays, useHere, useInside, type Inside, type Span } from "./data";
import { useFolder } from "./folder";
import { unnamed } from "./files/words";

/** "382k": a bucket's requests are many. */
const short = (n: number) => formatCount(n).replace(/\.0+(?=[kMB])/, "");
const count = { ...as.count, read: (v: number) => [short(v)] as const };
const readings: readonly Reading[] = [
  { key: "reads", name: "Reads", ...count },
  { key: "writes", name: "Writes", ...count },
  { key: "out", name: "Traffic out", also: { key: "cached", name: "from the cache" }, ...as.bytes },
  { key: "in", name: "Uploaded", ...as.bytes },
];
const stored: Reading = { key: "stored", name: "Stored", ...as.bytes };

export function Overview() {
  const { main, bucket } = useHere();
  const { asked, go } = usePageAddress();
  // Only ranges that show more than the one before: nothing is older than the bucket.
  const all = Object.keys(spans) as Span[];
  const ranges = all.filter((_, i) => !i || Date.now() - bucket.created_at > spans[all[i - 1]] * 86_400_000);
  const span = ranges.find((s) => s === asked.range) ?? ranges.find((s) => s === "30d") ?? ranges[0];
  const days = useDays(bucket.name, span);
  const inside = useInside(bucket.name);
  const bill = useSpend(pathOf(bucket.name), asked.month);
  const marks = useDeployMarks();
  const follow: Follow = useRef(() => {});
  const now = keeps(bucket);
  const below = useMemo(() => ({ ...stored, now }), [now]);
  const spend = bill.value && bill.value !== none && bill.value.metered ? bill.value : undefined;
  const born = Math.floor(bucket.created_at / 1000);
  const branch = bucket.id !== main.id;
  // What a branch shares with its parent is in it, and isn't counted as its own.
  const empty = !now && !bucket.objects && (!bucket.parent || (!inside.error && !inside.value?.total?.objects));
  if (empty && ((!days.value && !days.error) || (bucket.parent && !inside.value) || inside.value?.counting)) return <Wait />;
  // Nothing was ever in it.
  if (empty && !days.value?.series.stored?.some(Boolean)) return <First />;
  const quiet = branch && !now && !!days.value && !Object.values(days.value.series).some((of) => of?.some(Boolean));
  return (
    <div className="bu">
      <div className="bu-top">
        <BranchMenu />
        <Open />
        {!quiet && ranges.length > 1 && (
          <div className="rc-ranges" role="group" aria-label="Range">
            {ranges.map((s) => (
              <button key={s} aria-pressed={s === span} onPointerEnter={() => daysAhead(bucket.name, s)} onClick={() => go({ range: s === "30d" ? null : s, at: null })}>
                {s}
              </button>
            ))}
          </div>
        )}
      </div>
      <Damaged />
      {quiet ? (
        <p className="bu-quiet">Nothing has been read from this branch or written to it yet.</p>
      ) : (
        <Chart key={bucket.id} of={days} readings={readings} below={below} metric={asked.metric} pick={(metric) => go({ metric }, true)} since={born} marks={branch ? undefined : marks} follow={follow} />
      )}
      <div className="bu-both">
        <Holds />
        {(spend || !bill.value) && !quiet && (
          <Spend
            bill={spend}
            month={asked.month}
            late={bill.error ? bill.again : undefined}
            parts={{ stored: "Stored", out: "Traffic out", reads: "Reads", writes: "Writes" }}
            since={born}
            pick={(month) => go({ month }, true)}
            follow={follow}
          />
        )}
      </div>
    </div>
  );
}

const opened = { public: "Anyone with a link can open its files", partly: "Anyone with a link can open some of its files", private: "Only people and apps with access can open its files" } as const;
/** Who gets at what's in it, and which apps do. */
function Open() {
  const { main, bucket } = useHere();
  const { usedBy } = useOpenCard();
  const is = openness(bucket);
  return (
    <p className="bu-open">
      {is === "private" ? <Lock /> : <Globe />}
      <span>{opened[is]}</span>
      {/* They use the bucket itself, not its branches. */}
      {bucket.id === main.id && usedBy.length > 0 && <UsedBy />}
    </p>
  );
}

/** What a row says, and the part of the bar that's its. */
type Slice = { key: string; name: string; bytes: number; objects?: number; mark?: "open" | "private" | "old" | "trash"; run?: () => void };
const room = 6;
const marks = { open: Globe, private: Lock, old: History, trash: Trash2 } as const;

function slices(b: ReturnType<typeof useHere>["bucket"], i: Inside, to: (folder: string) => void, trash: () => void, old: () => void): Slice[] {
  const partly = openness(b) === "partly";
  const all = i.folders;
  const shown = all.slice(0, all.length > room + 1 ? room : room + 1);
  const rest = all.slice(shown.length);
  const add = (list: readonly { bytes: number; objects: number }[]) => ({ bytes: list.reduce((n, f) => n + f.bytes, 0), objects: list.reduce((n, f) => n + f.objects, 0) });
  const known = add([...all, ...(i.more ? [] : [i.loose])]);
  // Counted as it is now, a moment after the folders were.
  const whole = i.total ?? b;
  const left = { bytes: Math.max(0, whole.bytes - known.bytes), objects: Math.max(0, whole.objects - known.objects) };
  const rows: Slice[] = shown.map((f) => ({ key: f.path, name: f.path.replace(/\/$/, ""), ...f, mark: partly ? (f.open ? "open" : "private") : undefined, run: () => to(f.path) }));
  if (rest.length) rows.push({ key: "rest", name: `${formatCount(rest.length)} more folders`, ...add(rest), run: () => to("") });
  if (!i.more && i.loose.objects) rows.push({ key: "loose", name: "In no folder", ...i.loose, run: () => to("") });
  if (left.objects && (i.more || i.hidden.prefixes || i.hidden.objects)) rows.push({ key: "left", name: i.more ? (shown.length ? "Everything else" : "All files") : unnamed(i.hidden), ...left, mark: i.more ? undefined : "private", run: i.more ? () => to("") : undefined });
  if (b.version_bytes) rows.push({ key: "old", name: "Older versions", bytes: b.version_bytes, objects: b.versions, mark: "old", run: old });
  if (b.trash_bytes) rows.push({ key: "trash", name: "Trash", bytes: b.trash_bytes, mark: "trash", run: trash });
  return rows;
}

/** What it holds, by its folders. Names of folders, never of files. */
function Holds() {
  const { bucket } = useHere();
  const { go } = usePageAddress();
  const inside = useInside(bucket.name);
  const { visit } = useFolder();
  const rows = inside.value && slices(bucket, inside.value, (folder) => (visit(folder), go({ place: "files" })), () => go({ place: "files", show: "trash" }), () => go({ place: "settings", item: "old" }));
  const all = rows?.reduce((n, r) => n + r.bytes, 0) || 1;
  const counting = inside.value?.counting;
  const files = bucket.parent ? inside.value?.total?.objects : bucket.objects;
  return (
    <section className="bu-holds">
      <header>
        <h2>What&apos;s in it</h2>
        <span>
          {files !== undefined && `${formatCount(files)} ${files === 1 ? "file" : "files"}`}
          {counting && `, folders counted so far: ${Math.floor((counting.done / Math.max(1, counting.of)) * 100)}%`}
        </span>
      </header>
      {bucket.parent && <p>It shares the files {bucket.parent.name} had when it was made. Only what changes here is stored and paid for again.</p>}
      {rows ? (
        <>
          <div className="bu-bar" aria-hidden>
            {rows.map((r) => (
              <i key={r.key} data-mark={r.mark} style={{ flexGrow: r.bytes / all }} />
            ))}
          </div>
          <ul>
            {rows.map((r) => (
              <Row key={r.key} of={r} />
            ))}
          </ul>
        </>
      ) : inside.error ? (
        <Failed what="its folders" error={inside.error} again={inside.again} />
      ) : (
        <Wait />
      )}
    </section>
  );
}

function Row({ of: { name, bytes, objects, mark, run } }: { of: Slice }) {
  const Mark = mark && marks[mark];
  const says = (
    <>
      <i />
      <strong>{name}</strong>
      {Mark && <Mark aria-label={mark === "open" ? "Public" : mark === "private" ? "Private" : undefined} />}
      <span>{objects !== undefined && `${formatCount(objects)} ${mark === "old" ? (objects === 1 ? "version" : "versions") : objects === 1 ? "file" : "files"}`}</span>
      <b>{formatBytes(bytes)}</b>
    </>
  );
  return <li data-mark={mark}>{run ? <button onClick={run}>{says}</button> : <div>{says}</div>}</li>;
}
