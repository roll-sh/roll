import { useEffect, useMemo, useRef, useState } from "react";
import { Eye, RotateCw } from "lucide-react";
import type { BrowsedMessage, XDeath } from "@/lib/queues-api";
import { ApiError, callQuiet, formatBytes } from "@/lib/roll-api";
import { CopyButton } from "../copy";
import { Choice } from "../settings";
import { Button } from "../states";
import { Fact, Find, lineOf, notOpened, NotYours, Quiet, takesOver, useMay, useOpened, wholeOf } from "../stream/parts";
import { isListed, Recorded } from "../stream/opened";
import { at, queueAt, useOpenHost } from "./data";
import { formOf, keptFor, many, triedOf, whenExactly, whyOf, type Form } from "./words";

const page = 25;

/** What waits in a queue, once somebody asks for it. The server copies them: none is taken, and none changes its place. */
export function Messages({ queue, waits, stream }: { queue: string; waits: number; stream: boolean }) {
  const { id } = useOpenHost();
  const may = useMay();
  const [open, set] = useOpened<true>();
  return (
    <section>
      <div className="fl-title">
        <h3>Messages</h3>
      </div>
      {!may.contents ? (
        <NotYours>open messages</NotYours>
      ) : open ? (
        <Read queue={queue} waits={waits} stream={stream} close={() => set(undefined)} />
      ) : waits ? (
        <div className="fl-decide">
          <Button ref={takesOver} onClick={() => set(true)}>
            <Eye />
            Show messages
          </Button>
          <Quiet>They stay where they are.</Quiet>
          <Recorded path={at(id)} />
        </div>
      ) : (
        <Quiet>{stream ? "Nothing is kept." : "None waits."}</Quiet>
      )}
    </section>
  );
}

function Read({ queue, waits, stream, close }: { queue: string; waits: number; stream: boolean; close: () => void }) {
  const { id } = useOpenHost();
  const [list, put] = useState<readonly BrowsedMessage[]>([]);
  const [busy, work] = useState(true);
  const [wrong, say] = useState("");
  const [end, stop] = useState(false);
  const [term, find] = useState("");
  const [whole, open] = useState<number>();
  const word = term.trim().toLowerCase();
  const read = async (had: readonly BrowsedMessage[]) => {
    work(true);
    say("");
    try {
      const got = await callQuiet<BrowsedMessage[]>(`${queueAt(id, queue)}/messages?offset=${had.length}&count=${page}`);
      const has = new Set(had.map((m) => m.seq));
      put([...had, ...got.filter((m) => !has.has(m.seq))]);
      stop(got.length < page);
    } catch (e) {
      say(notOpened(e instanceof ApiError ? e.status : undefined, whyOf(e), isListed(at(id))));
    }
    work(false);
  };
  const first = useRef(false);
  useEffect(() => {
    if (first.current) return;
    first.current = true;
    void read([]);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once: another queue is another component
  }, []);
  const found = useMemo(() => (word ? list.filter((m) => `${m.routing_key} ${m.payload}`.toLowerCase().includes(word)) : list), [list, word]);
  const old = list.some((m) => m.received_ms && new Date(m.received_ms).toDateString() !== new Date().toDateString());
  return (
    <>
      <div className="fl-bar">
        <Find value={term} set={find} label="Find in these" />
        <span className="fl-quiet" role="status">
          {word ? `${found.length} of ${list.length}` : list.length ? `${many(list.length, "message")}, the ${stream ? "oldest" : "next"} one first` : ""}
        </span>
        <button className="rp-place" disabled={busy} onClick={() => void read([])}>
          <RotateCw />
          Read again
        </button>
        <button ref={takesOver} className="rp-place" onClick={close}>
          Hide
        </button>
      </div>
      {wrong && <Quiet bad>{wrong}</Quiet>}
      {found.length > 0 && (
        <ul className="fl-messages" data-dated={old || undefined} aria-label={`Messages in ${queue}`}>
          {found.map((m) => (
            <One key={m.seq} m={m} dated={old} open={whole === m.seq} toggle={() => open(whole === m.seq ? undefined : m.seq)} />
          ))}
        </ul>
      )}
      {!found.length && !wrong && <Quiet>{busy ? "Reading…" : word ? "None of these has that in it." : stream ? "Nothing is kept any more." : "None waits any more."}</Quiet>}
      {!end && list.length > 0 && waits > list.length && (
        <Button className="fl-more" disabled={busy} onClick={() => void read(list)}>
          {busy ? "Reading…" : "Show more"}
        </Button>
      )}
    </>
  );
}

const forms: readonly (readonly [Form, string])[] = [
  ["read", "To read"],
  ["raw", "As sent"],
  ["base64", "Base64"],
  ["hex", "Hex"],
];
const names: Record<string, string> = { content_type: "Content type", content_encoding: "Encoding", message_id: "Message id", correlation_id: "Correlation id", reply_to: "Reply to", expiration: "Expires after", priority: "Priority", type: "Type", user_id: "Login", app_id: "App", timestamp: "Sent at", cluster_id: "Cluster id" };
function One({ m, dated, open, toggle }: { m: BrowsedMessage; dated: boolean; open: boolean; toggle: () => void }) {
  const binary = m.payload_encoding === "base64";
  const [form, as] = useState<Form>(binary ? "base64" : "read");
  const { headers, delivery_mode, ...rest } = m.properties as { headers?: Record<string, unknown>; delivery_mode?: number };
  const text = open ? (form === "read" ? wholeOf(m.payload) : formOf(m.payload, binary, form)) : "";
  const time = m.received_ms ? whenExactly(m.received_ms) : "";
  return (
    <li data-open={open || undefined}>
      <button aria-expanded={open} onClick={toggle}>
        <time>{dated ? time : time.split(", ").pop()}</time>
        <code data-key>{m.routing_key}</code>
        <code>{binary ? `${formatBytes(m.payload_bytes)} that isn't text` : lineOf(m.payload) || "Empty"}</code>
      </button>
      {open && (
        <div>
          {!!m.x_death?.length && (
            <ul className="fl-tried">
              {m.x_death.map((d: XDeath, i) => (
                <li key={i}>{triedOf(d)}</li>
              ))}
            </ul>
          )}
          <pre>{text || "Empty"}</pre>
          <div className="fl-decide">
            <Choice label="Shown as" value={form} options={binary ? forms.filter(([f]) => f === "base64" || f === "hex") : forms} onChange={as} />
            <CopyButton label="Copy the message" text={text} />
          </div>
          <dl className="fl-facts">
            <Fact name="Sent through">{m.exchange || "Straight to the queue"}</Fact>
            <Fact name="Routing key">
              <code>{m.routing_key || "None"}</code>
            </Fact>
            {time && <Fact name="Came here">{time}</Fact>}
            <Fact name="Taken before">{m.delivery_count ? many(m.delivery_count, "time") : m.redelivered ? "Yes" : "No"}</Fact>
            <Fact name="Size">{formatBytes(m.payload_bytes)}</Fact>
            {delivery_mode && <Fact name="Kept when the server restarts">{delivery_mode === 2 ? "Yes" : "No"}</Fact>}
            {Object.entries(rest).map(([k, v]) => (
              <Fact key={k} name={names[k] ?? k}>
                <code>{k === "expiration" && Number(v) >= 0 ? keptFor(Number(v)) : wholeOf(v)}</code>
              </Fact>
            ))}
            {Object.entries(headers ?? {})
              .filter(([k]) => !(m.x_death?.length && /^x-(first-|last-)?death/.test(k)))
              .map(([k, v]) => (
                <Fact key={"h" + k} name={k}>
                  <code>{wholeOf(v)}</code>
                </Fact>
              ))}
          </dl>
        </div>
      )}
    </li>
  );
}
