import { useEffect, useMemo, useRef, useState } from "react";
import { Eye, Pause, Play } from "lucide-react";
import { operatorHeaders } from "@/lib/code-token";
import { ApiError, callQuiet, ROLL_API, type StreamRecord } from "@/lib/roll-api";
import { streamSse } from "@/lib/sse";
import { CopyButton } from "../copy";
import { Pick } from "../settings";
import { Button } from "../states";
import { at, topicAt, useOpenStream, type Topic } from "./data";
import { isListed, Recorded } from "./opened";
import { Find, lineOf, notOpened, NotYours, Quiet, takesOver, useMay, useOpened, wholeOf } from "./parts";
import { many, whenExactly, whyOf } from "./words";

type Message = StreamRecord & { key_encoding?: string; value_encoding?: string; headers?: { key: string; value: unknown; encoding?: string }[] };
const starts = [
  ["newest", "The newest"],
  ["new", "Only new ones"],
  ["first", "From the oldest"],
  ["time", "From a time"],
] as const;
type Start = (typeof starts)[number][0];
type Asked = { from: Start; time: string; partition: number };
const page = 100;
/** More than anybody reads: older ones leave the list while new ones come. */
const most = 500;
const idOf = (m: Message) => `${m.partition}:${m.offset}`;
const every = -1;

/** What's in a topic, once somebody asks for it: the newest as they come, or in order from some point. */
export function Messages({ topic }: { topic: Topic }) {
  const { id } = useOpenStream();
  const may = useMay();
  const [asked, ask] = useState<Asked>({ from: "newest", time: "", partition: every });
  const [open, set] = useOpened<Asked>();
  const change = (to: Partial<Asked>) => {
    const next = { ...asked, ...to };
    ask(next);
    // Somebody who has them open asked for these too.
    if (open && (next.from !== "time" || next.time)) set(next);
  };
  const ready = asked.from !== "time" || !!asked.time;
  return (
    <section>
      <div className="fl-title">
        <h3>Messages</h3>
        {may.contents && (
          <div className="fl-does">
            <Pick plain label="Which messages" value={asked.from} options={starts} onChange={(from) => change({ from })} />
            {asked.from === "time" && <input className="ls-text" type="datetime-local" aria-label="From" value={asked.time} onChange={(e) => change({ time: e.target.value })} />}
            {topic.partitions > 1 && <Pick plain label="Partition" value={asked.partition} options={[[every, "All partitions"], ...topic.partition_stats.slice(0, 200).map((p) => [p.partition, `Partition ${p.partition}`] as const)]} onChange={(partition) => change({ partition })} />}
          </div>
        )}
      </div>
      {!may.contents ? (
        <NotYours>open messages</NotYours>
      ) : open ? (
        <Read key={JSON.stringify(open)} topic={topic} asked={open} close={() => set(undefined)} />
      ) : (
        <div className="fl-decide">
          <Button ref={takesOver} disabled={!ready} onClick={() => set(asked)}>
            <Eye />
            Show messages
          </Button>
          <Recorded path={at(id)} />
        </div>
      )}
    </section>
  );
}

function Read({ topic, asked, close }: { topic: Topic; asked: Asked; close: () => void }) {
  const live = asked.from === "newest" || asked.from === "new";
  const { list, wrong, state, goes, pause, older, again } = useMessages(topic, asked, live);
  const [term, find] = useState("");
  const [whole, open] = useState("");
  const word = term.trim().toLowerCase();
  const found = useMemo(() => (word ? list.filter((m) => `${lineOf(m.key)} ${typeof m.value === "string" ? m.value : JSON.stringify(m.value)}`.toLowerCase().includes(word)) : list), [list, word]);
  // Partitions don't start on the same day.
  const old = list.some((m) => new Date(m.timestamp).toDateString() !== new Date().toDateString());
  return (
    <>
      <div className="fl-bar">
        <Find value={term} set={find} label="Find in these" />
        <span className="fl-quiet" role="status">
          {word ? `${found.length} of ${list.length}` : list.length ? many(list.length, "message") : ""}
          {live && goes && list.length > 0 && ", new ones on top"}
        </span>
        {live && (
          <button className="rp-place" onClick={pause}>
            {goes ? <Pause /> : <Play />}
            {goes ? "Pause" : "Go on"}
          </button>
        )}
        <button ref={takesOver} className="rp-place" onClick={close}>
          Hide
        </button>
      </div>
      {wrong && (
        <Quiet bad>
          {wrong}{" "}
          {again && (
            <button className="rp-place" onClick={again}>
              Try again
            </button>
          )}
        </Quiet>
      )}
      {found.length > 0 && (
        <ul className="fl-messages" data-dated={old || undefined} aria-label={`Messages in ${topic.name}`}>
          {found.map((m) => (
            <One key={idOf(m)} m={m} dated={old} open={whole === idOf(m)} toggle={() => open(whole === idOf(m) ? "" : idOf(m))} />
          ))}
        </ul>
      )}
      {!found.length && !wrong && <Quiet>{state === "asking" ? "Reading…" : word ? "None of these has that in it." : asked.from === "new" || topic.records === 0 ? "Waiting for the next one." : "There's nothing from then on."}</Quiet>}
      {older && (
        <Button className="fl-more" disabled={state === "asking"} onClick={older}>
          {state === "asking" ? "Reading…" : "Show more"}
        </Button>
      )}
    </>
  );
}

function One({ m, dated, open, toggle }: { m: Message; dated: boolean; open: boolean; toggle: () => void }) {
  const value = wholeOf(m.value);
  return (
    <li data-open={open || undefined}>
      <button aria-expanded={open} onClick={toggle}>
        <time>{dated ? whenExactly(m.timestamp) : whenExactly(m.timestamp).split(", ").pop()}</time>
        <code data-key>{lineOf(m.key)}</code>
        <code>{lineOf(m.value) || "Empty"}</code>
      </button>
      {open && (
        <div>
          <pre>{value || "Empty"}</pre>
          <dl className="fl-facts">
            {m.key !== null && (
              <div>
                <dt>Key</dt>
                <dd>
                  <code>{wholeOf(m.key)}</code>
                </dd>
              </div>
            )}
            {m.headers?.map((h, i) => (
              <div key={h.key + i}>
                <dt>{h.key}</dt>
                <dd>
                  <code>{wholeOf(h.value)}</code>
                </dd>
              </div>
            ))}
            <div>
              <dt>Where</dt>
              <dd>
                Partition {m.partition}, offset {m.offset.toLocaleString("en-US")}
              </dd>
            </div>
            <div>
              <dt>Sent</dt>
              <dd>{whenExactly(m.timestamp)}</dd>
            </div>
          </dl>
          {m.value_encoding === "base64" && <Quiet>It isn&apos;t text, so it&apos;s shown as base64.</Quiet>}
          <CopyButton label="Copy the message" text={value} />
        </div>
      )}
    </li>
  );
}

/** Follows the newest, or reads a page at a time from where it was asked to. */
function useMessages(topic: Topic, { from, time, partition }: Asked, live: boolean) {
  const { id } = useOpenStream();
  const path = topicAt(id, topic.name);
  const listed = () => isListed(at(id));
  const only = partition === every ? "" : `&partitions=${partition}`;
  const [list, put] = useState<readonly Message[]>([]);
  const [state, set] = useState<"asking" | "here">("asking");
  const [wrong, say] = useState("");
  const [goes, go] = useState(true);
  const [cursor, keep] = useState<string>();
  const last = useRef<string>(undefined);
  const [turn, retry] = useState(0);
  const [refused, no] = useState(false);

  useEffect(() => {
    if (!live || !goes) return;
    // Many come at once at the start: they're drawn together.
    let some: Message[] = [];
    let later: ReturnType<typeof setTimeout> | undefined;
    const draw = () => {
      later = undefined;
      const came = some;
      some = [];
      put((had) => {
        const has = new Set(had.map(idOf));
        const next = came.filter((m) => !has.has(idOf(m)));
        return next.length ? [...next, ...had].sort((a, b) => b.timestamp - a.timestamp || b.offset - a.offset).slice(0, most) : had;
      });
      set("here");
    };
    const each = Math.max(5, Math.ceil(page / (partition === every ? topic.partitions : 1)));
    const stop = streamSse(`${ROLL_API}${path}/tail?from=${from === "new" ? "latest" : `-${each}`}${only}`, {
      headers: () => ({ ...operatorHeaders(), ...(last.current && { "last-event-id": last.current }) }),
      stopOn: (status) => status < 500 || status === 503,
      onStopped: (status) => {
        set("here");
        no(status === 403);
        say(notOpened(status, "", listed()));
      },
      onOpen: (is) => is && (later ??= setTimeout(draw, 400)),
      onEvent: (e) => {
        if (e.event === "error") return say(whyOf(new Error((JSON.parse(e.data) as { error: string }).error)));
        if (e.event !== "record") return;
        if (e.id) last.current = e.id;
        some.push(JSON.parse(e.data) as Message);
        later ??= setTimeout(draw, 80);
      },
    });
    return () => {
      stop();
      clearTimeout(later);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- a topic that gets a partition goes on as it was
  }, [path, live, goes, from, only, turn]);

  const more = async (after?: string) => {
    set("asking");
    say("");
    try {
      const start = after ? `cursor=${after}` : from === "time" ? `timestamp=${new Date(time).getTime()}` : "from=earliest";
      const got = await callQuiet<{ records: Message[]; cursor: string }>(`${path}/records?limit=${page}&${start}${only}`);
      put((had) => [...had, ...got.records.sort((a, b) => a.timestamp - b.timestamp || a.offset - b.offset)]);
      keep(got.records.length ? got.cursor : undefined);
    } catch (e) {
      const status = e instanceof ApiError ? e.status : undefined;
      no(status === 403);
      say(notOpened(status, whyOf(e), listed()));
    }
    set("here");
  };
  const again = () => {
    say("");
    set("asking");
    if (live) go(true), retry(turn + 1);
    else void more(list.length ? cursor : undefined);
  };
  const first = useRef(false);
  useEffect(() => {
    if (live || first.current) return;
    first.current = true;
    void more();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once: another question is another component
  }, []);
  return { list, wrong, state, goes, pause: () => go(!goes), older: !live && cursor && !wrong ? () => void more(cursor) : undefined, again: refused || !wrong ? undefined : again };
}
