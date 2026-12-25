import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronRight, Files, RotateCcw } from "lucide-react";
import { useKnown } from "@/lib/known";
import { ApiError } from "@/lib/roll-api";
import { esJson, searchApi, type SearchBackup, type SearchRestore } from "@/lib/search-api";
import { snapshotRows, type SnapshotInfo, type SnapshotRow } from "@/lib/search-snapshots";
import { usePageAddress } from "../address";
import { sizeOf } from "../chart";
import { Still } from "../doing";
import { inWords } from "../nosql/data";
import { AskAdmins } from "../people";
import { Button } from "../states";
import { dateAt } from "../trace";
import { besideOf, bringing, comesAs, copied, type Bringing } from "./copied";
import { calledIn, markOf, moment, pathOf, useIndexes, useInfo, useSearch, why } from "./data";
import { asksToKeep, goesOf, staysSaid, type Goes } from "./goes";

/** Where the daily ones are, on every cluster roll makes. */
const DAILY = "found-snapshots";
const MANY = 12;
const whole = (state: string) => state === "SUCCESS" || state === "PARTIAL";

/** One copy a day, for longer than its history goes: an index of one is brought back beside what's there, never over it. */
export function Copies() {
  const { cluster: c, can } = useSearch();
  const heard = useKnown<SearchBackup[] | null>(`${pathOf(c.id)}/backups`, {
    read: () =>
      searchApi.backups(c.id).catch((e) => {
        if (e instanceof ApiError && (e.status === 404 || e.status === 403)) return null;
        throw e;
      }),
  });
  if (c.spend_capped_at) return null;
  // An older server has only the engine's own list. It's an admin's who may see contents, and wakes the cluster.
  if (heard.value === null) return can.manage && can.contents ? <Asked /> : null;
  return <Listed copies={heard.value?.filter((b) => whole(b.state))} wrong={heard.value ? undefined : heard.error} again={heard.again} />;
}

function Section({ says, action, children }: { says: ReactNode; action?: ReactNode; children?: ReactNode }) {
  return (
    <section className="ns-held se-copies">
      <header>
        <h2>A copy of every day</h2>
        <span>{says}</span>
        {action}
      </header>
      {children}
    </section>
  );
}
const useKept = () => {
  const days = useInfo()?.backup_days;
  return days ? `For what's longer ago: one a day, kept for ${inWords(days * 86_400)}` : "For what's longer ago";
};
function Elsewhere() {
  const { can } = useSearch();
  const { go } = usePageAddress();
  return can.manage && can.contents ? (
    <button className="ns-follow" onClick={() => go({ place: "tools", item: "snapshots", at: null, to: null })}>
      Keep some in a bucket of your own
    </button>
  ) : null;
}

function Listed({ copies, wrong, again }: { copies?: readonly SearchBackup[]; wrong?: Error; again: () => Promise<void> }) {
  const { cluster: c, all, can, again: readAgain } = useSearch();
  const kept = useKept();
  const indexes = useIndexes(c);
  const path = `${pathOf(c.id)}/backups/restores`;
  const read = () => searchApi.restores(c.id);
  const back = useKnown<SearchRestore[]>(copies?.length ? path : null, { read });
  const going = back.value?.filter((r) => r.state === "running").length ?? 0;
  useKnown<SearchRestore[]>(going ? path : null, { every: 3000, read });
  const [open, choose] = useState("");

  // One is done: it's among its indexes now.
  const before = useRef(going);
  const listAgain = indexes.again;
  useEffect(() => {
    if (going < before.current) void Promise.all([listAgain(), readAgain()]);
    before.current = going;
  }, [going, listAgain, readAgain]);

  const name = calledIn(all, c);
  if (!copies)
    return (
      <Section says={kept} action={wrong && <Button onClick={() => void again()}>Try again</Button>}>
        {wrong && (
          <p role="alert" className="ns-notdone">
            The list couldn&apos;t be read.
          </p>
        )}
      </Section>
    );
  const bring = copies.length > 0 && can.change;
  return (
    <Section says={!copies.length ? `${name} has none yet` : bring ? `Bring back one index from any of them${c.status.state === "asleep" ? `. That wakes ${name}` : ""}` : kept}>
      {copies.map((b) => (
        <Day key={b.name} at={b.taken_at} name={b.name} count={b.holds.length} size={b.bytes} partial={b.state === "PARTIAL"} open={open === b.name} toggle={() => choose(open === b.name ? "" : b.name)}>
          <Holds of={b} runs={back.value ?? []} there={indexes.value?.map((i) => i.index)} at={indexes.at} again={back.again} />
        </Day>
      ))}
      {copies.length > 0 && !can.change && (
        <p className="se-kept">
          You can&apos;t bring one back here. <AskAdmins environment={markOf(c)} />
        </p>
      )}
      {copies.length > 0 ? <Elsewhere /> : <Daily key={c.id} />}
    </Section>
  );
}

/** Its first one would be here by now. Whether somebody switched them off nobody knows, so it's only offered. */
const DUE = 2 * 86_400;
function Daily() {
  const { cluster: c, all, can } = useSearch();
  const info = useInfo();
  const [is, set] = useState<"asked" | "on" | "not">();
  const name = calledIn(all, c);
  if (!can.manage || c.parent_id || !info?.backups_on_update || Date.now() / 1000 - c.created_at < DUE) return null;
  const start = async () => {
    set("asked");
    await searchApi.update(c.id, { backups: true }).then(
      () => set("on"),
      // It has a plan already: its first copy is still to come.
      (e) => set(e instanceof ApiError && e.status === 409 ? "on" : "not"),
    );
  };
  if (is === "on")
    return (
      <p className="se-kept" role="status">
        It makes one every day now. The first comes within a day.
      </p>
    );
  return (
    <div className="se-daily">
      <p>{is === "not" ? "That didn't work just now." : `One copy a day, kept for ${inWords(info.backup_days * 86_400)}. It wakes ${name} once a day, and what only a copy still holds is charged as storage.`}</p>
      <Button disabled={is === "asked"} onClick={() => void start()}>
        {is === "asked" ? "Setting it up" : is === "not" ? "Try again" : "Make one every day"}
      </Button>
    </div>
  );
}

function Day({ at, name, count, size, partial, open, toggle, children }: { at: number; name: string; count: number; size?: number | null; partial: boolean; open: boolean; toggle: () => void; children: ReactNode }) {
  return (
    <>
      <div>
        <button className="ns-hold" aria-expanded={open} onClick={toggle}>
          <ChevronRight />
          <span>{at ? moment(at) : name}</span>
          <small>{`${count} ${count === 1 ? "index" : "indexes"}${size ? `, ${sizeOf(size).join(" ")}` : ""}${partial ? ", not all of it" : ""}`}</small>
        </button>
      </div>
      {open && <ul>{children}</ul>}
    </>
  );
}

/** How long what came of one is said beside it. Later it's an index like the others. */
const SAID = 86_400;

function Holds({ of: b, runs, there, at, again }: { of: SearchBackup; runs: readonly SearchRestore[]; there?: readonly string[]; /** When `there` was heard (ms). */ at: number; again: () => Promise<void> }) {
  const { cluster: c, can } = useSearch();
  const [asked, ask] = useState<{ index: string; from: number }>();
  const [wrong, say] = useState<{ index: string; why: string }>();
  const [term, find] = useState("");
  const has = term.trim().toLowerCase();
  const here = copied(there ?? []);
  const now = Date.now() / 1000;
  const last = (index: string) => runs.find((r) => r.backup === b.name && r.index === index && (r.state === "running" || now - (r.finished_at ?? now) < SAID));

  const bring = async (h: SearchBackup["holds"][number]) => {
    if (h.deletes_after !== undefined && !(await asksToKeep([{ name: h.name, after: h.deletes_after, policy: h.policy }]))) return;
    ask({ index: h.name, from: performance.now() });
    say(undefined);
    const taken = [...(there ?? []), ...runs.filter((r) => r.state === "running").map((r) => r.as)];
    try {
      for (let left = 5; ; left--) {
        const as = comesAs(h.name, taken, dateAt(b.taken_at));
        try {
          await searchApi.bringBack(c.id, b.name, h.name, as);
          break;
        } catch (e) {
          // What a sleeping one holds isn't known here, so its name may be taken. A stream that's only partly in the copy can't have its own.
          if (!left || !(e instanceof ApiError) || !(e.status === 409 || (e.status === 400 && h.stream && as === h.name))) throw e;
          taken.push(as);
        }
      }
    } catch (e) {
      say({ index: h.name, why: why(e) });
    }
    await again();
    ask(undefined);
  };

  const shown = b.holds.filter((h) => !has || h.name.toLowerCase().includes(has));
  return (
    <>
      {b.holds.length > MANY && (
        <li>
          <input className="ls-text" data-words="" aria-label="Find an index" placeholder="Find an index" value={term} onChange={(e) => find(e.target.value)} onKeyDown={(e) => e.key === "Escape" && term && (e.preventDefault(), e.stopPropagation(), find(""))} />
        </li>
      )}
      {shown.map((h) => {
        const r = last(h.name);
        // It may have been deleted since, unless its indexes were last heard before it was back.
        const back = r?.state === "done" && (!there || r.finished_at! * 1000 > at || r.indices.some((i) => there.includes(i))) ? r : undefined;
        const failed = asked?.index === h.name || r?.state === "running" ? undefined : wrong?.index === h.name ? wrong.why : r?.state === "failed" ? why(r.error ?? "It didn't come back") : undefined;
        return (
          <Held key={h.name} name={h.name} size={h.bytes} back={back && { is: back.as, indexes: back.indices }} without={back && back.as === h.name ? back.aliases_left : undefined} stays={back && back.as !== h.name ? staysSaid(c.flavor === "opensearch", false, h.deletes_after === undefined ? [] : [{ name: h.name, after: h.deletes_after, policy: h.policy }]) : undefined} failed={failed}>
            {r?.state === "running" ? <Coming since={r.started_at} /> : asked?.index === h.name ? <Still says="Bringing it back" from={asked.from} /> : !back && can.change && <Bring beside={here.includes(h.name)} off={!!asked} go={() => void bring(h)} />}
          </Held>
        );
      })}
      {!b.holds.length && <li>No index of your own.</li>}
      {b.holds.length > 0 && !shown.length && <li>None of its indexes is called that.</li>}
    </>
  );
}

/** The server knows since when, by the clock on the wall. */
function Coming({ since }: { since: number }) {
  const from = useMemo(() => performance.now() - Math.max(0, Date.now() - since * 1000), [since]);
  return <Still says="Bringing it back" from={from} />;
}

const Bring = ({ beside, off, go }: { beside: boolean; off: boolean; go: () => void }) => (
  <button className="rp-place" disabled={off} onClick={go}>
    <RotateCcw />
    {beside ? "Bring it back beside today's" : "Bring it back"}
  </button>
);

/** One of a copy's: what's happening to it, or where it is now that it's back. */
function Held({ name, size, back, without, stays, failed, children }: { name: string; size?: number | null; back?: { is: string; indexes: readonly string[] }; without?: readonly string[]; /** That nothing deletes it. */ stays?: string; failed?: string; children?: ReactNode }) {
  const { go } = usePageAddress();
  const several = back && back.indexes.length > 1;
  const stream = several && back.is === name;
  return (
    <>
      <li>
        <Files />
        <span title={name}>{name}</span>
        {!!size && <small>{sizeOf(size).join(" ")}</small>}
        {back ? (
          <button className="rp-place" onClick={() => go({ place: "indexes", index: several && !stream ? null : back.is, at: null, to: null })}>
            {back.is === name ? "It's back. Open it" : several ? `It's back as ${back.indexes.length} indexes, ${back.indexes[0]} and on. Open them` : `It's back as ${back.is}. Open it`}
          </button>
        ) : (
          <em>{children}</em>
        )}
      </li>
      {!!without?.length && <li data-why="">{`Something else is called ${without.join(", ")} now, so it came back without ${without.length > 1 ? "those names" : "that name"}.`}</li>}
      {stays && <li data-why="">{stays}</li>}
      {failed && (
        <li role="alert" data-why="" className="ns-notdone">
          {failed}
        </li>
      )}
    </>
  );
}

/** From a server without a list of its own. */
function Asked() {
  const { cluster: c, all, again } = useSearch();
  const kept = useKept();
  const indexes = useIndexes(c);
  const [copies, set] = useState<SnapshotRow[]>();
  const [open, choose] = useState("");
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const name = calledIn(all, c);
  const read = async () => {
    work(true);
    say("");
    try {
      const { snapshots } = await esJson<{ snapshots: SnapshotInfo[] }>(c.id, "GET", `/_snapshot/${DAILY}/_all`);
      set(snapshotRows({ [DAILY]: snapshots }).filter((s) => whole(s.state)));
      void again();
    } catch (e) {
      // It was made without them, or before there were any.
      if (/repository_missing|missing/i.test(String(e))) set([]);
      else say(why(e));
    }
    work(false);
  };
  return (
    <Section
      says={copies ? (copies.length ? "Bring back one index from any of them" : `${name} has none yet`) : kept}
      action={
        !copies && (
          <Button disabled={busy} onClick={() => void read()}>
            {busy ? "Reading" : c.status.state === "asleep" ? "Wake it and show them" : "Show them"}
          </Button>
        )
      }
    >
      {wrong && (
        <p role="alert" className="ns-notdone">
          {wrong}
        </p>
      )}
      {copies?.map((s) => (
        <Day key={s.name} at={(s.startMs ?? 0) / 1000} name={s.name} count={copied(s.indices).length} partial={s.state === "PARTIAL"} open={open === s.name} toggle={() => choose(open === s.name ? "" : s.name)}>
          <AskedHolds of={s} there={indexes.value?.map((i) => i.index)} again={async () => void (await Promise.all([indexes.again(), again()]))} />
        </Day>
      ))}
      {copies && <Elsewhere />}
    </Section>
  );
}

function AskedHolds({ of: s, there, again }: { of: SnapshotRow; there?: readonly string[]; again: () => Promise<void> }) {
  const { cluster: c } = useSearch();
  const [busy, work] = useState<{ index: string; from: number }>();
  const [back, set] = useState<Record<string, string[]>>({});
  const [goes, know] = useState<Record<string, Goes[]>>({});
  const [wrong, say] = useState<{ index: string; why: string }>();
  const bring = async (index: string) => {
    work({ index, from: performance.now() });
    say(undefined);
    try {
      const taken = [...(there ?? []), ...Object.values(back).flat()];
      const those = await goesOf(c, besideOf(s.indices, [index], taken));
      if (!(await asksToKeep(those))) return work(undefined);
      know((was) => ({ ...was, [index]: those }));
      const [{ body, comes }] = bringing(s.indices, [index], taken, dateAt((s.startMs ?? 0) / 1000), c.flavor === "opensearch") as [Bringing];
      const { snapshot } = await esJson<{ snapshot: { indices: string[] } }>(c.id, "POST", `/_snapshot/${encodeURIComponent(s.repository)}/${encodeURIComponent(s.name)}/_restore?wait_for_completion=true`, body);
      set((was) => ({ ...was, [index]: snapshot.indices.length ? copied(snapshot.indices) : copied(comes) }));
      await again();
    } catch (e) {
      say({ index, why: why(e) });
    }
    work(undefined);
  };
  return copied(s.indices).map((index) => (
    <Held key={index} name={index} back={back[index] && { is: back[index][0]!, indexes: back[index] }} stays={back[index] && back[index][0] !== index ? staysSaid(c.flavor === "opensearch", back[index].length > 1, goes[index]) : undefined} failed={wrong?.index === index ? wrong.why : undefined}>
      {busy?.index === index ? <Still says="Bringing it back" from={busy.from} /> : <Bring beside={copied(there ?? []).includes(index)} off={!!busy} go={() => void bring(index)} />}
    </Held>
  ));
}
