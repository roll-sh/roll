import { useMemo, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { setKnown } from "@/lib/known";
import { call, streams } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { Choice, DeleteForGood, Folded, Pick, Setting } from "../settings";
import { Button, Heard, Say } from "../states";
import { at, groupAt, groupOf, useGroup, useOpenStream, useTopic, type Group, type Groups as All, type Part, type Reader } from "./data";
import { Fact, Find, Folds, One, Quiet, Split, To, upper, useDo, useMay, useWide, type Row } from "./parts";
import { Back } from "./topics";
import { listed, many, movesBy, movesTo, saysMoves, since, standing, stuckOf, when, type Goal } from "./words";

export function Groups() {
  const { groups } = useOpenStream();
  return <Heard of={groups} what="who reads it">{(all) => <List all={all} />}</Heard>;
}

function List({ all }: { all: All }) {
  const { asked, go } = usePageAddress();
  const wide = useWide();
  const [term, find] = useState("");
  const word = term.trim().toLowerCase();
  const only = asked.show === "behind";
  const rows = useMemo(() => {
    const each = all.list.map((g): Row & { rank: number } => {
      const whole = all.whole[g.group_id];
      const how = whole && standing(whole);
      const readers = g.members + g.http_consumers;
      const topics = whole?.on.map((t) => t.topic) ?? [];
      return {
        id: g.group_id,
        name: g.group_id,
        under: how?.since ? `${readers ? "Not read" : "Nobody connected"} ${how.since}` : topics.length ? (topics.length > 2 ? `${topics[0]} and ${topics.length - 1} more` : listed(topics)) : readers ? many(readers, "reader") : "Nobody connected",
        end: how?.says ?? (g.lag ? `${formatCount(g.lag)} behind` : "Caught up"),
        bad: how?.bad,
        rank: how?.bad ? 2 : how?.says === "Not in use" ? 0 : 1,
      };
    });
    return each.sort((a, b) => b.rank - a.rank);
  }, [all]);
  const behind = rows.filter((r) => r.bad).length;
  const shown = rows.filter((r) => r.id.toLowerCase().includes(word) && (!only || r.bad));
  const open = asked.item ?? (wide ? shown[0]?.id : undefined);
  if (!rows.length) return <Say title="Nobody reads it with a group yet">An app that gives a group id when it connects shows up here, with how far it has read.</Say>;
  return (
    <Split
      what="Groups"
      rows={shown}
      at={open}
      head={
        <>
          <Find value={term} set={find} label={`Find in ${many(rows.length, "group")}`} />
          {(behind > 0 || only) && (
            <button className="rp-place" aria-pressed={only} onClick={() => go({ show: only ? null : "behind", item: null }, true)}>
              Behind {behind}
            </button>
          )}
        </>
      }
      none={<Quiet>{word ? `No group is called ${term.trim()}.` : "Every group keeps up."}</Quiet>}
    >
      {open && <OneGroup key={open} id={open} />}
    </Split>
  );
}

function OneGroup({ id }: { id: string }) {
  const { id: stream } = useOpenStream();
  const heard = useGroup(stream, id);
  return <One what="group" name={id} of={heard}>{(g) => <Whole g={g} again={heard.again} />}</One>;
}

const holder = (g: Group, topic: string, partition: number) => g.readers.find((r) => r.holds.some(([t, parts]) => t === topic && parts.includes(partition)));

function Whole({ g, again }: { g: Group; again: () => Promise<void> }) {
  const may = useMay();
  const how = standing(g);
  const last = Math.max(0, ...g.on.map((t) => t.last ?? 0));
  return (
    <>
      <Back>All groups</Back>
      <header className="fl-one-head">
        <h2>{g.id}</h2>
      </header>
      <p className="fl-says" data-bad={how.bad ? "" : undefined}>
        {how.why}.
      </p>
      <Stuck g={g} />
      <dl className="fl-figures">
        <Fact name="Behind by">{g.lag ? many(g.lag, "message") : "Nothing"}</Fact>
        <Fact name="Readers">{g.readers.length || "None"}</Fact>
        {!stuckOf(g).length && <Fact name="Last read">{last ? upper(since(last * 1000)) : "Not yet"}</Fact>}
      </dl>
      {g.on.map((t) => (
        <OnTopic key={t.topic} g={g} topic={t.topic} lag={t.lag} parts={t.parts} />
      ))}
      <section>
        <div className="fl-title">
          <h3>Connected</h3>
        </div>
        {g.readers.length ? (
          <ul className="fl-lines">
            {g.readers.map((r) => (
              <li key={r.id}>
                <div>
                  <strong>{r.name}</strong>
                  <span>{r.from}</span>
                  <em>{holdsOf(r)}</em>
                </div>
              </li>
            ))}
          </ul>
        ) : (
          <Quiet>Nobody. When its app connects again it goes on from where it stopped.</Quiet>
        )}
      </section>
      {may.remove && (
        <Folds>
          <Folded title="Move or delete">
            <Move g={g} again={again} />
          </Folded>
        </Folds>
      )}
    </>
  );
}
function holdsOf(r: Reader) {
  const n = r.holds.reduce((n, [, parts]) => n + parts.length, 0);
  return n ? many(n, "partition") : "No partition left for it";
}

/** Who holds what isn't being read: the one to look at. */
function Stuck({ g }: { g: Group }) {
  const by = new Map<Reader, string[]>();
  for (const s of stuckOf(g))
    for (const p of s.partitions) {
      const r = holder(g, s.topic, p);
      if (r) by.set(r, [...(by.get(r) ?? []), String(p)]);
    }
  if (!by.size) return null;
  return (
    <div className="fl-stuck">
      {[...by].slice(0, 3).map(([r, parts]) => (
        <p key={r.id}>
          <b>{r.name}</b>
          {r.from && ` at ${r.from}`} holds {parts.length > 1 ? "them" : "it"}
          {by.size > 1 && `: ${listed(parts)}`}.
        </p>
      ))}
      <p>It&apos;s connected and doesn&apos;t say it has read anything. Its logs say why. When you stop it, the others take over what it holds.</p>
    </div>
  );
}

const room = 8;
function OnTopic({ g, topic, lag, parts }: { g: Group; topic: string; lag: number; parts: readonly Part[] }) {
  const [all, show] = useState(false);
  const most = Math.max(1, ...parts.map((p) => p.lag));
  const late = parts.filter((p) => p.lag).sort((a, b) => b.lag - a.lag);
  const shown = all ? parts : late.slice(0, room);
  return (
    <section>
      <div className="fl-title">
        <h3>
          <To change={{ place: "topics", item: topic, show: null }}>{topic}</To>
        </h3>
        <span className="fl-quiet">{lag ? `${formatCount(lag)} behind` : "Caught up"}</span>
      </div>
      {shown.length > 0 && (
        <ul className="fl-parts">
          {shown.map((p) => {
            const stuck = p.lag >= 100 && stuckOf(g).some((s) => s.topic === topic && s.partitions.includes(p.partition));
            return (
              <li key={p.partition} title={`Read to ${p.read.toLocaleString("en-US")}${p.end === null ? "" : ` of ${p.end.toLocaleString("en-US")}`}`}>
                <span>Partition {p.partition}</span>
                <i data-bad={stuck || !g.readers.length ? "" : undefined}>
                  <i style={{ width: (p.lag / most) * 100 + "%" }} />
                </i>
                <b>{p.lag ? formatCount(p.lag) : "Caught up"}</b>
                <small>
                  {holder(g, topic, p.partition)?.name}
                  {all && ` ${p.read.toLocaleString("en-US")}${p.end === null ? "" : ` of ${p.end.toLocaleString("en-US")}`}`}
                </small>
                <time>{p.last ? since(p.last * 1000) : ""}</time>
              </li>
            );
          })}
        </ul>
      )}
      {(all || parts.length > shown.length) && (
        <button className="rp-place fl-rest" onClick={() => show(!all)}>
          {all ? "Show only what's behind" : shown.length ? `${many(parts.length - shown.length, "more partition")}${late.length <= room ? ", caught up" : ""}` : many(parts.length, "partition")}
        </button>
      )}
    </section>
  );
}

const tos = [
  ["earliest", "The oldest"],
  ["latest", "The newest"],
  ["time", "A time"],
] as const;
/** Makes a group that isn't running start from somewhere else, or takes it away. */
function Move({ g, again }: { g: Group; again: () => Promise<void> }) {
  const { id, groups } = useOpenStream();
  const { go } = usePageAddress();
  const [topic, pick] = useState(g.on[0]?.topic ?? "");
  const [to, set] = useState<(typeof tos)[number][0]>("latest");
  const [time, at_] = useState("");
  const { busy, wrong, run } = useDo();
  const [done, say] = useState<{ says: string; /** Where it stood, to go back to. */ was: readonly Part[]; topic: string } | null>(null);
  const { value: open } = useTopic(id, topic || null);
  const parts = g.on.find((t) => t.topic === topic)?.parts ?? [];
  const upTo = !!open?.effective_configs["cleanup.policy"]?.value.includes("compact");
  if (g.readers.length)
    return (
      <Quiet>
        {many(g.readers.length, "reader")} {g.readers.length === 1 ? "is" : "are"} connected. Stop your app first: a group can&apos;t be moved or deleted while it&apos;s reading.
      </Quiet>
    );
  const move = async () => {
    const from = to === "time" ? when(new Date(time).getTime()) : to === "earliest" ? "the oldest message" : "the newest message";
    const goal: Goal = to === "time" ? { to, ms: new Date(time).getTime() } : { to };
    if (!(await confirmAction(`Start ${g.id} from ${from} of ${topic}? ${saysMoves(movesBy(goal, parts, open?.partition_stats), goal, upTo)}`, { action: "Move it", danger: true }))) return;
    void run("move", "It wasn't moved", async () => {
      const now = await call<Parameters<typeof groupOf>[0]>("POST", `${groupAt(id, g.id)}/reset`, { topic, to: goal.to === "time" ? `timestamp:${goal.ms}` : goal.to });
      const stands = groupOf(now).on.find((t) => t.topic === topic)?.parts ?? [];
      const moved = movesTo(parts, (p) => stands.find((s) => s.partition === p.partition)?.read ?? p.read, open?.partition_stats);
      say({ says: `Moved to ${from}. ${saysMoves(moved, null, upTo)}`, was: moved.skips || moved.again ? parts : [], topic });
      await Promise.all([again(), groups.again()]);
    });
  };
  const putBack = ({ was, topic }: NonNullable<typeof done>) =>
    run("back", "It wasn't put back everywhere", async () => {
      for (const p of was) await call("POST", `${groupAt(id, g.id)}/reset`, { topic, to: String(p.read), partitions: [p.partition] });
      say({ says: "It's back where it was.", was: [], topic });
      await Promise.all([again(), groups.again()]);
    });
  return (
    <div className="fl-rules">
      {topic && (
        <Setting
          name="Start again from"
          control={
            <>
              {g.on.length > 1 && <Pick label="Topic" value={topic} options={g.on.map((t) => [t.topic, t.topic] as const)} onChange={pick} />}
              <Choice label="Start again from" value={to} options={tos} onChange={set} />
              {to === "time" && <input className="ls-text" type="datetime-local" aria-label="Time" value={time} onChange={(e) => at_(e.target.value)} />}
              <Button disabled={!!busy || (to === "time" && !time)} onClick={() => void move()}>
                {busy === "move" ? "Moving…" : "Move it"}
              </Button>
            </>
          }
        />
      )}
      {wrong && <Quiet bad>{wrong}</Quiet>}
      {done && (
        <p className="fl-quiet" role="status">
          {!wrong && done.says}{" "}
          {done.was.length > 0 && (
            <button className="rp-place" disabled={!!busy} onClick={() => void putBack(done)}>
              {busy === "back" ? "Putting it back…" : "Put it back"}
            </button>
          )}
        </p>
      )}
      <DeleteForGood
        name={g.id}
        what="group"
        says="How far it has read is forgotten. The messages stay."
        done={async () => {
          await streams.deleteGroup(id, g.id);
          go({ item: null }, true);
          setKnown<All>(`${at(id)}/groups?whole`, (all) => ({ ...all, list: all.list.filter((x) => x.group_id !== g.id) }));
          void groups.again();
        }}
      />
    </div>
  );
}
