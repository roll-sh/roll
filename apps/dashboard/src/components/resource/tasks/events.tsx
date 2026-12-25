import { useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";
import type { EventContents, TaskEvent } from "@/lib/tasks-api";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { useOpenCard } from "../open";
import { Button, Heard } from "../states";
import { contentsOf, read, usePages, useRun, useTasks, type Sent } from "./data";
import { To } from "./overview";
import { Chip, Choose } from "./pick";
import { CopyId, Fact, Held } from "./run";
import { Older } from "./runs";
import { blank } from "./start";
import { said, when, whenExactly } from "./words";

/** The newest events: what they're called, when they came and how many runs they began. Never what they hold. */
export function Events() {
  const { base, fns, begin } = useTasks();
  const { can } = useOpenCard();
  const { asked, go } = usePageAddress();
  const { name } = asked;
  const first = useKnown<{ list: readonly Sent[]; more: string | null }>(`${base}/events?name=${name ?? ""}`, { every: 5000, read: () => read.events(base, { name, limit: 50 }) });
  const { list, older } = usePages(name ?? "", first, (cursor) => read.events(base, { name, cursor, limit: 50 }));
  const starts = new Map<string, string[]>();
  for (const f of fns) for (const t of f.triggers) if (t.event) starts.set(t.event, [...(starts.get(t.event) ?? []), f.id]);
  const names = [...new Set([...starts.keys(), ...list.map((e) => e.name)])].map((id) => ({ id, says: starts.get(id)?.join(", ") }));
  return (
    <div className="tk">
      <div className="tk-top">
        <h2>Events</h2>
        <div className="tk-filters">
          {name ? <Chip clear={() => go({ name: null, item: null })}>{name}</Chip> : names.length > 1 && <Choose items={names} label="Every event" what="events" pick={(name) => go({ name, item: null })} />}
          {can.change && <Button onClick={() => begin({ ...blank, kind: "event", event: name ?? "" })}>Send one</Button>}
        </div>
      </div>
      <Heard of={first} what="its events">
        {() =>
          list.length ? (
            <>
              <ul className="tk-runs">
                {list.map((e) => (
                  <li key={e.id}>
                    <To className="tk-run tk-line" change={{ item: e.id }} aria-current={asked.item === e.id || undefined}>
                      <strong>{e.name}</strong>
                      <span>{e.runs.length > 1 ? `Began ${e.runs.length} runs` : e.runs.length ? "Began a run" : "Began nothing"}</span>
                      <time>{when(e.at)}</time>
                    </To>
                  </li>
                ))}
              </ul>
              <Older ask={older} says="Events are kept as long as runs are, usually 7 days." />
            </>
          ) : (
            <p className="tk-quiet tk-none">{name ? `No ${name} came lately.` : "No event has come yet."}</p>
          )
        }
      </Heard>
    </div>
  );
}

function Began({ id }: { id: string }) {
  const { base } = useTasks();
  const { value: r } = useRun(base, id);
  return (
    <li>
      <To change={{ place: "runs", item: id }}>
        <span>{r?.fn ?? id}</span>
        <span data-bad={r?.status === "failed" ? "" : undefined}>{r ? said[r.status] : ""}</span>
      </To>
    </li>
  );
}
export function OneEvent({ id }: { id: string }) {
  const { base } = useTasks();
  const { go } = usePageAddress();
  const path = `${base}/events/${encodeURIComponent(id)}`;
  const event = useKnown<Sent>(path, { read: () => callQuiet<TaskEvent>(path).then((e) => ({ id: e.id, name: e.name, at: e.ts, runs: e.runs ?? [] })) });
  return (
    <Beside title={event.value?.name ?? "Event"} close={() => go({ item: null })}>
      <div className="tk-one">
        <Heard of={event} what="this event">
          {(e) => (
            <>
              <dl className="tk-facts">
                <Fact name="Came">{whenExactly(e.at)}</Fact>
                <Fact name="Id">
                  <CopyId id={e.id} />
                </Fact>
              </dl>
              <div>
                <h3>Began</h3>
                {e.runs.length ? (
                  <ul className="tk-calls">
                    {e.runs.slice(0, 20).map((r) => (
                      <Began key={r} id={r} />
                    ))}
                  </ul>
                ) : (
                  <p className="tk-quiet">No function starts on it, or its condition said no.</p>
                )}
                {e.runs.length > 20 && <p className="tk-quiet">And {e.runs.length - 20} more.</p>}
              </div>
              <Held
                says="Show its data"
                open={async () => {
                  const d = await contentsOf<EventContents>(path);
                  return [["Data", d.data], ["User", d.user ?? undefined], ["Its own id", d.dedup_id]];
                }}
              />
            </>
          )}
        </Heard>
      </div>
    </Beside>
  );
}
