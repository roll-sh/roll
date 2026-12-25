import { useMemo, useState } from "react";
import { ArrowLeft, Plus, Send as SendIcon } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { unlessHeld } from "@/lib/held-key";
import { setKnown } from "@/lib/known";
import { call, formatBytes, streams } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { Choice, DeleteForGood, Folded, Pick, Setting } from "../settings";
import { Button, Say } from "../states";
import { at, topicAt, useOpenStream, useTopic, type Group, type Stream, type Topic } from "./data";
import { Messages } from "./messages";
import { Fact, Find, Folds, One, Quiet, sendsForm, Split, To, type Row, upper, useDo, useMay, useWide } from "./parts";
import { day, goesByTime, keptFor, many, since, standing, stuckOf } from "./words";

const readersOf = (whole: Readonly<Record<string, Group>> | undefined, topic: string) =>
  Object.values(whole ?? {})
    .flatMap((g) => g.on.filter((t) => t.topic === topic).map((t) => ({ g, lag: t.lag, how: standing(g), stuck: stuckOf(g).some((s) => s.topic === topic) })))
    .sort((a, b) => b.lag - a.lag || a.g.id.localeCompare(b.g.id));

export function Topics() {
  const { stream, groups } = useOpenStream();
  const { asked } = usePageAddress();
  const may = useMay();
  const wide = useWide();
  const [term, find] = useState("");
  const word = term.trim().toLowerCase();
  const all = stream.topic_list;
  const rows = useMemo(
    () =>
      all
        .filter((t) => t.name.toLowerCase().includes(word))
        .map((t): Row => {
          const on = readersOf(groups.value?.whole, t.name);
          const bad = on.find((r) => r.how.bad && r.lag);
          return { id: t.name, name: t.name, under: many(t.partitions, "partition"), end: bad ? `${formatCount(bad.lag)} behind` : on.length === 1 ? on[0].g.id : on.length ? many(on.length, "group") : "", bad: !!bad };
        })
        .sort((a, b) => Number(!!b.bad) - Number(!!a.bad)),
    [all, word, groups.value],
  );
  const open = asked.item ?? (wide ? rows[0]?.id : undefined);
  if (!all.length)
    return (
      <Say title="There are no topics yet" action={may.change && <NewTopic />}>
        {stream.settings.auto_create_topics ? "The first message sent to a new name makes one." : "A message is sent to a topic, so make one first."}
      </Say>
    );
  return (
    <Split
      what="Topics"
      rows={rows}
      at={open}
      head={
        <>
          <Find value={term} set={find} label={`Find in ${many(all.length, "topic")}`} />
          {may.change && <NewTopic />}
        </>
      }
      none={<Quiet>No topic is called {term.trim()}.</Quiet>}
    >
      {open && <OneTopic key={open} name={open} />}
    </Split>
  );
}

const sizes = [1, 3, 6, 12, 24, 48] as const;
function NewTopic() {
  const { id, stream, heard } = useOpenStream();
  const { go } = usePageAddress();
  const [open, show] = useState(false);
  const [name, call_] = useState("");
  const [parts, split] = useState<number>(3);
  const [keep, keeps] = useState<"time" | "key">("time");
  const { busy, wrong, run } = useDo();
  const bad = name && !/^[A-Za-z0-9._-]{1,249}$/.test(name) ? "Letters, digits, dots, dashes and underscores" : "";
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-button">
        <Plus />
        New topic
      </PopoverTrigger>
      <PopoverPopup align="start" className="fl-pop">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void run("make", "It wasn't made", async () => {
              const made = await streams.createTopic(id, name, parts, keep === "key" ? { "cleanup.policy": "compact" } : {});
              setKnown<Stream>(at(id), (s) => ({ ...s, topic_list: [...s.topic_list.filter((t) => t.name !== made.name), { id: made.id, name: made.name, partitions: made.partitions, created_at: made.created_at, configs: made.configs }] }));
              show(false);
              call_("");
              go({ place: "topics", item: made.name });
              void heard.again();
            });
          }}
        >
          <label className="fl-field">
            <span>Name</span>
            <input className="ls-text" autoFocus value={name} onChange={(e) => call_(e.target.value.trim())} placeholder="order.placed" autoComplete="off" spellCheck={false} aria-invalid={!!bad} aria-describedby={bad ? "fl-name-wrong" : undefined} />
            {bad && <small id="fl-name-wrong" data-bad="">{bad}</small>}
          </label>
          <div className="fl-field">
            <span>Partitions</span>
            <Pick label="Partitions" value={parts} options={sizes.map((n) => [n, String(n)] as const)} onChange={split} />
            <small>As many readers of one group can share the work. You can add more later, not take any away.</small>
          </div>
          <div className="fl-field">
            <span>Keeps</span>
            <Choice label="Keeps" value={keep} options={[["time", `Everything, ${kept(stream.settings.retention_ms ?? week)}`], ["key", "The newest of each key"]]} onChange={keeps} />
          </div>
          {wrong && <Quiet bad>{wrong}</Quiet>}
          <Button type="submit" data-main="" disabled={!name || !!bad || !!busy}>
            {busy ? "Making it…" : "Make the topic"}
          </Button>
        </form>
      </PopoverPopup>
    </Popover>
  );
}
const week = 7 * day;
const kept = (ms: number) => (ms < 0 ? "forever" : `for ${keptFor(ms)}`);

function OneTopic({ name }: { name: string }) {
  const { id } = useOpenStream();
  const heard = useTopic(id, name);
  return <One what="topic" name={name} of={heard}>{(t) => <Whole topic={t} again={heard.again} />}</One>;
}

/** The way back to the list, where there's room for only one of the two. */
export function Back({ children }: { children: string }) {
  const { go } = usePageAddress();
  return (
    <button className="rp-place fl-back" onClick={() => go({ item: null })}>
      <ArrowLeft />
      {children}
    </button>
  );
}

function Whole({ topic, again }: { topic: Topic; again: () => Promise<void> }) {
  const { groups } = useOpenStream();
  const may = useMay();
  const on = readersOf(groups.value?.whole, topic.name);
  const newest = Math.max(0, ...topic.partition_stats.map((p) => p.max_timestamp ?? 0));
  const config = (key: string) => topic.effective_configs[key]?.value ?? topic.configs[key];
  const compact = config("cleanup.policy")?.includes("compact");
  const broken = topic.partition_stats.filter((p) => p.error);
  // What isn't uploaded yet is only on this disk.
  const stored = topic.partition_stats.reduce((n, p) => n + (p.error ? 0 : p.remote_bytes + p.pending_upload_bytes), 0);
  return (
    <>
      <Back>All topics</Back>
      <header className="fl-one-head">
        <h2>{topic.name}</h2>
        {may.change && <Send topic={topic} again={again} />}
      </header>
      <dl className="fl-figures">
        <Fact name="Last message">{newest ? upper(since(newest)) : "None yet"}</Fact>
        <Fact name="Messages">{formatCount(topic.records)}</Fact>
        <Fact name="Stored">{formatBytes(stored)}</Fact>
        <Fact name="Kept">{compact ? "The newest of each key" : upper(kept(Number(config("retention.ms") ?? week)))}</Fact>
      </dl>
      {broken.length > 0 && <Quiet bad>{`Partition ${broken[0].partition} can't be read: ${broken[0].error}`}</Quiet>}
      <section>
        <div className="fl-title">
          <h3>Read by</h3>
        </div>
        {on.length ? (
          <ul className="fl-lines">
            {on.map(({ g, lag, how, stuck }) => (
              <li key={g.id}>
                <To change={{ place: "groups", item: g.id }}>
                  <strong>{g.id}</strong>
                  <span>{g.readers.length ? many(g.readers.length, "reader") : how.says === "Not in use" ? "Not in use" : "Nobody connected"}</span>
                  <em data-bad={stuck || (how.bad && lag && !g.readers.length) ? "" : undefined}>{!lag ? "Caught up" : how.bad ? `${formatCount(lag)} behind` : how.says === "Not in use" ? "" : `Reading, ${formatCount(lag)} left`}</em>
                </To>
              </li>
            ))}
          </ul>
        ) : (
          <Quiet>{groups.value ? "No group reads it. An app that reads without one isn't seen here." : groups.error ? "Couldn't read who reads it." : ""}</Quiet>
        )}
      </section>
      <Messages topic={topic} />
      <Folds>
        <Folded title="Partitions" says={topic.partitions}>
          <Partitions topic={topic} />
        </Folded>
        {(may.change || may.remove) && (
          <Folded title="Settings">
            <Rules topic={topic} again={again} policy={config("cleanup.policy") ?? "delete"} keeps={Number(config("retention.ms") ?? week)} most={Number(config("retention.bytes") ?? -1)} />
          </Folded>
        )}
      </Folds>
    </>
  );
}

function Partitions({ topic }: { topic: Topic }) {
  return (
    <div className="fl-table">
      <table>
        <thead>
          <tr>
            {["", "Messages", "Offsets", "Stored", "Only on disk", "Files", "Last message"].map((h) => (
              <th key={h}>{h}</th>
            ))}
          </tr>
        </thead>
        <tbody>
          {topic.partition_stats.map((p) => (
            <tr key={p.partition}>
              <td>{p.partition}</td>
              {p.error ? (
                <td colSpan={6} data-bad="">
                  {p.error}
                </td>
              ) : (
                <>
                  <td>{(p.high_watermark - p.log_start_offset).toLocaleString("en-US")}</td>
                  <td>
                    {p.log_start_offset.toLocaleString("en-US")} to {p.high_watermark.toLocaleString("en-US")}
                  </td>
                  <td>{formatBytes(p.remote_bytes)}</td>
                  <td>{formatBytes(p.pending_upload_bytes)}</td>
                  <td>{p.chunks + p.segments}</td>
                  <td>{p.max_timestamp > 0 ? since(p.max_timestamp) : "None"}</td>
                </>
              )}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

const lengths = [1, 3, 7, 14, 30, 90, 365].map((d) => d * day);
/** What a topic keeps and how it's split. What makes messages go takes the right to delete. */
type Rule = {
  topic: Topic;
  again: () => Promise<void>;
  /** `cleanup.policy`: "delete", "compact" or both. */
  policy: string;
  /** How long, in ms, and how many bytes of a partition. -1 is no limit. */
  keeps: number;
  most: number;
};
function Rules({ topic, again, policy, keeps, most }: Rule) {
  const compact = policy.includes("compact");
  const [asks, ask] = useState(false);
  const { id, heard } = useOpenStream();
  const { go } = usePageAddress();
  const may = useMay();
  const { busy, wrong, run } = useDo();
  const patch = (body: object, not = "Not saved") =>
    run("save", not, async () => {
      await call("PATCH", topicAt(id, topic.name), body);
      await Promise.all([again(), heard.again()]);
    });
  const shorter = (ms: number) => ms >= 0 && (keeps < 0 || ms < keeps);
  return (
    <div className="fl-rules" aria-busy={!!busy}>
      {may.remove && (
        <Setting
          name="Keeps"
          control={
            <Choice
              label="Keeps"
              value={compact ? "key" : "time"}
              options={[["time", "Everything for a while"], ["key", "The newest of each key"]]}
              onChange={async (to) => {
                ask(false);
                if (to === (compact ? "key" : "time")) return;
                if (to === "time" && goesByTime({ policy, keeps, most })) return ask(true);
                if (to === "key" && !(await confirmAction(`Keep only the newest of each key in ${topic.name}? Older messages with the same key are deleted, and can't be brought back. A message without a key is refused from then on.`, { action: "Keep the newest", danger: true }))) return;
                void patch({ configs: { "cleanup.policy": to === "key" ? "compact" : null } });
              }}
            />
          }
        >
          {asks && compact && (
            <BackToTime
              what={goesByTime({ policy, keeps, most })!}
              keep={keeps < 0 ? "Keep the limit" : `Keep for ${keptFor(keeps)}`}
              busy={!!busy}
              back={() => ask(false)}
              choose={(forever) => void patch({ configs: { "cleanup.policy": null, ...(forever && { "retention.ms": "-1", ...(most >= 0 && { "retention.bytes": "-1" }) }) } }).then((ok) => ok && ask(false))}
            />
          )}
        </Setting>
      )}
      {may.remove && !compact && (
        <Setting
          name="How long"
          control={
            <Pick
              label="How long messages are kept"
              value={keeps}
              options={[...new Set([...lengths, keeps].filter((n) => n >= 0))].sort((a, b) => a - b).map((n) => [n, keptFor(n)] as const).concat([[-1, "Forever"]])}
              onChange={async (ms) => {
                if (shorter(ms) && !(await confirmAction(`Keep messages for ${keptFor(ms)}? Those in ${topic.name} that are older are deleted, and can't be brought back.`, { action: "Remove the older ones", danger: true }))) return;
                void patch({ configs: { "retention.ms": String(ms) } });
              }}
            />
          }
        />
      )}
      {may.change && (
        <Setting
          name="Partitions"
          hint="More of them let more readers share the work. They can't be taken away."
          control={
            <Pick
              label="Partitions"
              value={topic.partitions}
              options={[...new Set([topic.partitions, ...sizes.filter((n) => n > topic.partitions), topic.partitions * 2])].sort((a, b) => a - b).map((n) => [n, String(n)] as const)}
              onChange={async (n) => {
                if (await confirmAction(`Split ${topic.name} into ${n} partitions? A key can go to another partition from then on, so its messages may be read out of order for a moment. It can't be undone.`, { action: "Split it" })) void patch({ partitions: n });
              }}
            />
          }
        />
      )}
      {wrong && <Quiet bad>{wrong}</Quiet>}
      {may.remove && (
        <DeleteForGood
          name={topic.name}
          what="topic"
          says="Its messages go, and so does how far each group has read it."
          done={async () => {
            await streams.deleteTopic(id, topic.name);
            go({ item: null }, true);
            setKnown<Stream>(at(id), (s) => ({ ...s, topic_list: s.topic_list.filter((t) => t.name !== topic.name) }));
            void heard.again();
          }}
        />
      )}
    </div>
  );
}

/** A topic that kept the newest of each key, however old, gets a limit again. Nothing has to go for that: forever is offered first. */
function BackToTime({ what, keep, busy, back, choose }: { what: string; keep: string; busy: boolean; back: () => void; choose: (forever: boolean) => void }) {
  return (
    <div
      className="fl-sure"
      role="alertdialog"
      aria-label="Keep everything for a while"
      onKeyDown={(e) => {
        unlessHeld(e);
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        back();
      }}
    >
      <p>{what}</p>
      <div className="fl-ends">
        <Button autoFocus onClick={back}>
          Cancel
        </Button>
        <Button data-danger="" disabled={busy} onClick={() => choose(false)}>
          {keep}
        </Button>
        <Button data-main="" disabled={busy} onClick={() => choose(true)}>
          Keep forever
        </Button>
      </div>
    </div>
  );
}

function Send({ topic, again }: { topic: Topic; again: () => Promise<void> }) {
  const { id } = useOpenStream();
  const { asked, go } = usePageAddress();
  const [key, name] = useState("");
  const [value, write] = useState("");
  const [sent, say] = useState("");
  const { busy, wrong, run } = useDo();
  const keyed = topic.effective_configs["cleanup.policy"]?.value.includes("compact");
  return (
    <Popover
      open={asked.send === "1"}
      onOpenChange={(open) => {
        say("");
        go({ send: open ? "1" : null }, true);
      }}
    >
      <PopoverTrigger className="rp-button">
        <SendIcon />
        Send a message
      </PopoverTrigger>
      <PopoverPopup align="end" className="fl-pop">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void run("send", "It wasn't sent", async () => {
              const { offsets } = await streams.produce(id, topic.name, { key: key || undefined, value });
              say(`Sent. It's in partition ${offsets[0].partition}, at offset ${offsets[0].offset.toLocaleString("en-US")}.`);
              void again();
            });
          }}
        >
          <label className="fl-field">
            <span>Message</span>
            <textarea autoFocus value={value} onChange={(e) => write(e.target.value)} placeholder='{"order": "ord_1"}' spellCheck={false} onKeyDown={sendsForm} />
          </label>
          <label className="fl-field">
            <span>Key</span>
            <input className="ls-text" value={key} onChange={(e) => name(e.target.value)} placeholder={keyed ? "sku_1" : "None"} autoComplete="off" spellCheck={false} />
            <small>{keyed ? "This topic keeps the newest of each key, so a message needs one." : "Messages with the same key are read in the order they were sent."}</small>
          </label>
          {wrong && <Quiet bad>{wrong}</Quiet>}
          {sent && !wrong && <Quiet>{sent}</Quiet>}
          <Button type="submit" data-main="" disabled={!value || (keyed && !key) || !!busy}>
            {busy ? "Sending…" : "Send"}
          </Button>
        </form>
      </PopoverPopup>
    </Popover>
  );
}
