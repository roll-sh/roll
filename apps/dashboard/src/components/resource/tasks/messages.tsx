import { useState } from "react";
import { Ban, Pause, Play, Plus, Send, Trash2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { saving, setKnown, useKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { call, callQuiet } from "@/lib/roll-api";
import type { MsgState, Queue, QueueUpdate, Topic } from "@/lib/tasks-api";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { useOpenCard } from "../open";
import { as, Chart, type Reading } from "../chart";
import { AddLine, Amount, Folded, Line, Lines, Pick, TextField } from "../settings";
import { Button, Heard } from "../states";
import { contentsOf, messageContents, plain, read, useDays, useLetter, useMade, usePages, useQueues, useTasks, useTopics, type Letter, type OpenLetter } from "./data";
import { daily, To } from "./overview";
import { Chip, Choose, Find } from "./pick";
import { CopyId, Fact, Held } from "./run";
import { Older } from "./runs";
import { blank } from "./start";
import { behindOf, endpointsOf, lasted, ledOf, movedOf, rateOf, stillOf, until, waitsOf, when, whenExactly } from "./words";

const kinds: readonly (readonly [MsgState | "", string])[] = [
  ["", "All"],
  ["pending", "Waiting"],
  ["active", "On the way"],
  ["delivered", "Delivered"],
  ["failed", "Failed"],
  ["canceled", "Canceled"],
];
const dot: Record<MsgState, string> = { pending: "queued", active: "running", delivered: "completed", failed: "failed", canceled: "canceled" };
const inside = { run: "Calls a function's app", tick: "A schedule's turn", timer: "Wakes a run", flush: "Starts a batch" } as const;
/** Whom it's for. */
const forWhom = (l: Letter) => (l.kind === "http" ? l.url!.replace(/^https?:\/\//, "") : l.kind === "pull" ? `Whoever takes from ${l.queue}` : inside[l.kind]);
function howOf(l: Letter) {
  if (l.cut) return `Cut short, sent again ${until(l.due)}`;
  if (l.state === "pending") return l.last?.failed ? `${l.last.status ?? "No answer"}, tried again ${until(l.due)}` : l.due > Date.now() + 1000 ? `Goes out ${until(l.due)}` : "Waits for its turn";
  if (l.state === "failed") return l.kind === "pull" ? "Never finished" : `${l.last?.status ?? "No answer"}, after ${l.tries} ${l.tries === 1 ? "try" : "tries"}`;
  if (l.state === "delivered") return l.tries > 1 ? `Delivered at try ${l.tries}` : "";
  return l.state === "active" ? "On the way" : "Canceled";
}
const count = (n: number, one: string) => `${formatCount(n)} ${n === 1 ? one : one + "s"}`;

const readings: readonly Reading[] = [daily("delivered", "Delivered"), daily("failed_tries", "Failed tries"), daily("given_up", "Given up"), daily("tries", "Tries"), daily("came", "Data in", as.bytes), daily("went", "Data out", as.bytes)];
/** How sending went over the last 30 days, all queues together. */
function Sending() {
  const { base } = useTasks();
  const { asked, go } = usePageAddress();
  const made = useMade(useOpenCard().card.ref);
  const days = useDays(base, "30d", made);
  const t = days.value?.totals;
  if (!t?.delivered && !t?.failed_tries && !t?.given_up) return null;
  return (
    <div className="tk-sending">
      <Chart of={days} readings={readings} metric={asked.metric} pick={(metric) => go({ metric }, true)} since={made} />
    </div>
  );
}

export function Messages() {
  const { base, begin, busy, act } = useTasks();
  const { can } = useOpenCard();
  const { asked, go } = usePageAddress();
  const queues = useQueues(base);
  const [term, type] = useState("");
  const { queue, label, topic } = asked;
  const state = kinds.find(([k]) => k === asked.show)?.[0] || undefined;
  const own = asked.all === "1";
  const of = { state, queue, label, topic, all: own ? "true" : undefined, limit: 50 };
  const key = JSON.stringify(of);
  const first = useKnown<{ list: readonly Letter[]; more: string | null }>(`${base}/messages?${key}`, { every: 5000, read: () => read.letters(base, of) });
  const { list, older } = usePages(key, first, (cursor) => read.letters(base, { ...of, cursor }));
  const mine = (queues.value ?? []).filter((q) => !q.name.startsWith("fn:"));
  const whose = [queue && `in ${queue}`, topic && `from the topic ${topic}`, label && `with the label ${label}`].filter(Boolean).join(" ");
  const cancel = async () => {
    const says = `Cancel every message that waits ${whose || "here, in every queue and out of one"}? They aren't sent. Those being sent now may still arrive, but aren't tried again. Each can be sent again by hand while it's kept.`;
    if (!(await confirmAction(says, { action: "Cancel them all", keep: "Go back", word: whose ? undefined : "cancel" }))) return;
    const done = await act("cancel-all", "They weren't canceled", () => call<{ canceled: number }>("POST", `${base}/messages/cancel`, whose ? { queue, label, topic } : { all: true }));
    if (!done) return;
    showNotice({ text: done.got.canceled ? `${count(done.got.canceled, "message")} canceled` : "None was waiting" });
    void first.again();
    void queues.again();
  };
  return (
    <div className="tk">
      <Sending />
      <Queues />
      <Topics />
      <div className="tk-top">
        <h2>Messages</h2>
        {can.change && (
          <div className="tk-filters">
            {can.manage && (
              <Button disabled={busy === "cancel-all"} onClick={() => void cancel()}>
                <Ban />
                Cancel all that wait
              </Button>
            )}
            <Button onClick={() => begin({ ...blank, kind: "message", queue: queue ?? "", ...(topic && { to: "topic", name: topic }) })}>
              <Send />
              Send one
            </Button>
          </div>
        )}
      </div>
      <div className="tk-top tk-low">
        <div className="tk-filters">
          {kinds.map(([k, name]) => (
            <button key={k} className="rp-place" aria-pressed={k === (state ?? "")} onClick={() => go({ show: k || null, item: null })}>
              {name}
            </button>
          ))}
          <button className="rp-place" aria-pressed={own} title="The calls roll makes for functions, schedules and waits" onClick={() => go({ all: own ? null : "1", item: null })}>
            roll&apos;s own too
          </button>
        </div>
        <div className="tk-filters">
          {topic && <Chip clear={() => go({ topic: null, item: null })}>{topic}</Chip>}
          {queue ? <Chip clear={() => go({ queue: null, item: null })}>{queue}</Chip> : mine.length > 1 && <Choose items={mine.map((q) => ({ id: q.name }))} label="Every queue" what="queues" pick={(queue) => go({ queue, item: null })} />}
          {label ? (
            <Chip clear={() => go({ label: null, item: null })}>{label}</Chip>
          ) : (
            <Find
              value={term}
              set={type}
              label="A label, or a message's id"
              onEnter={() => {
                const v = term.trim();
                if (!v) return;
                go(/^(msg_|[0-9a-f-]{20,}$)/.test(v) ? { item: v } : { label: v, item: null });
                type("");
              }}
            />
          )}
        </div>
      </div>
      <Heard of={first} what="its messages">
        {() =>
          list.length ? (
            <>
              <ul className="tk-runs">
                {list.map((l) => (
                  <li key={l.id}>
                    <To className="tk-run" change={{ item: l.id }} aria-current={asked.item === l.id || undefined}>
                      <i data-is={dot[l.state]} />
                      <strong>{forWhom(l)}</strong>
                      <span data-bad={l.state === "failed" ? "" : undefined}>{howOf(l)}</span>
                      <span>{l.state === "delivered" && l.last ? lasted(l.last.ms) : ""}</span>
                      <time>{when(l.at)}</time>
                    </To>
                  </li>
                ))}
              </ul>
              <Older ask={older} says="Messages are kept for a while after they end." />
            </>
          ) : (
            <p className="tk-quiet tk-none">{state || queue || label || topic ? "No message is like that now." : "No message was sent yet."}</p>
          )
        }
      </Heard>
    </div>
  );
}

const limitsOf = (q: Queue) => [q.parallelism && `${q.parallelism} at once`, q.rate && rateOf(q.rate), q.retries != null && `${q.retries} more tries`, q.timeout_ms && `up to ${lasted(q.timeout_ms)} each`].filter(Boolean).join(", ") || "No limits";
const waiting = (q: Queue) => (q.stats?.ready ?? 0) + (q.stats?.scheduled ?? 0);
function depthOf(q: Queue) {
  const s = q.stats;
  if (!s) return "";
  const says = [s.ready && `${formatCount(s.ready)} waiting`, s.active && `${formatCount(s.active)} on the way`, s.scheduled && `${formatCount(s.scheduled)} for later`].filter(Boolean).join(", ");
  return says || "Empty";
}
const queueOf = (base: string, name: string) => `${base}/queues/${encodeURIComponent(name)}`;
/** As a queue is called where it's spoken of: a function's own by its function. */
const called = (q: Queue) => q.name.replace(/^fn:/, "");
export function useQueue() {
  const { base, act } = useTasks();
  const list = `${base}/queues`;
  const show = (name: string, to: Partial<Queue>) => setKnown<Queue[]>(list, (all) => all.map((q) => (q.name === name ? { ...q, ...to } : q)));
  const pause = async (q: Queue, paused: boolean, undone = false) => {
    show(q.name, { paused });
    if (!(await act(q.name, `${called(q)} wasn't ${paused ? "paused" : "resumed"}`, () => saving(list, () => call("POST", `${queueOf(base, q.name)}/${paused ? "pause" : "resume"}`))))) return show(q.name, { paused: !paused });
    showNotice({ text: paused ? `${called(q)} is paused. Its messages wait.` : `${called(q)} is on again`, action: undone ? undefined : { label: "Undo", run: () => void pause(q, !paused, true) } });
  };
  const change = async (name: string, to: QueueUpdate, back?: QueueUpdate) => {
    const done = await act(name, "It wasn't changed", () => saving(list, () => call<Queue>("PUT", queueOf(base, name), to)));
    if (!done) return;
    const { stats: _, ...now } = done.got;
    show(name, { parallelism: undefined, rate: undefined, retries: undefined, timeout_ms: undefined, ...now });
    showNotice({ text: back ? "Counts from the next message" : "Undone", action: back && { label: "Undo", run: () => void change(name, back) } });
  };
  return { pause, change };
}

/** Rows a list shows before it's asked for the rest. */
const some = 6;
function Queues() {
  const { base, act, busy } = useTasks();
  const { can } = useOpenCard();
  const { asked, go } = usePageAddress();
  const queues = useQueues(base);
  const { pause } = useQueue();
  const [every, all] = useState(false);
  const known = queues.value ?? [];
  const mine = known.filter((q) => !q.name.startsWith("fn:")).sort((a, b) => waiting(b) - waiting(a) || a.name.localeCompare(b.name));
  const own = known.filter((q) => q.name.startsWith("fn:") && (q.paused || waiting(q) + (q.stats?.active ?? 0))).sort((a, b) => Number(b.paused) - Number(a.paused));
  const add = async (name: string) => {
    if (!(await act("new-queue", `${name} wasn't made`, () => call("PUT", queueOf(base, name), {})))) return;
    await queues.again();
    go({ item: `queue:${name}` });
  };
  return (
    <section className="tk-group">
      <div className="tk-top">
        <h2>
          Queues <small>{mine.length || ""}</small>
        </h2>
      </div>
      <Heard of={queues} what="its queues">
        {() => (
          <>
            {mine.length ? (
              <ul className="tk-table">
                {(every ? mine : mine.slice(0, some)).map((q) => (
                  <li key={q.name} data-off={q.paused || undefined} data-here={asked.queue === q.name || undefined}>
                    <To className="tk-fn" change={{ queue: asked.queue === q.name ? null : q.name, item: null }} aria-current={asked.queue === q.name || undefined}>
                      <strong>{q.name}</strong>
                      <span>{limitsOf(q)}</span>
                    </To>
                    <span>{depthOf(q)}</span>
                    <span>{q.paused ? "Paused" : ""}</span>
                    <span className="tk-does">
                      <To className="rp-place" change={{ item: `queue:${q.name}` }}>
                        {can.change ? "Change" : "Limits"}
                      </To>
                      {can.change && (
                        <button className="rp-place" disabled={busy === q.name} onClick={() => void pause(q, !q.paused)}>
                          {q.paused ? "Resume" : "Pause"}
                        </button>
                      )}
                    </span>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="tk-quiet">None yet. A queue holds messages back, so that only so many go out at once.</p>
            )}
            {mine.length > some && !every && (
              <button className="ls-add" onClick={() => all(true)}>
                Show {mine.length - some} more
              </button>
            )}
            {own.length > 0 && (
              <p className="tk-quiet tk-none">
                Functions have queues of their own:{" "}
                {own.slice(0, 4).map((q, i) => (
                  <span key={q.name}>
                    {i > 0 && "; "}
                    <To change={{ place: "functions", item: called(q) }}>{called(q)}</To> {[q.paused && "paused", depthOf(q).toLowerCase()].filter(Boolean).join(", ")}
                  </span>
                ))}
                {own.length > 4 && `; and ${own.length - 4} more`}.
              </p>
            )}
            {can.change && (
              <AddLine hint="emails" check={(v) => (known.some((q) => q.name === v) ? "There is one with that name." : named(v))} add={(v) => void add(v)}>
                New queue
              </AddLine>
            )}
          </>
        )}
      </Heard>
    </section>
  );
}
const named = (v: string) => (/^[\w\-.:/]{1,128}$/.test(v) && !v.startsWith("fn:") ? undefined : "Letters, digits and - _ . : /");

function Topics() {
  const { base, act } = useTasks();
  const { can } = useOpenCard();
  const { asked, go } = usePageAddress();
  const topics = useTopics(base);
  const known = topics.value ?? [];
  const add = async (name: string) => {
    // Adding no address makes one that isn't there, and leaves one that somebody made meanwhile as it is.
    const made = await act("new-topic", `${name} wasn't made`, () => call<Topic>("POST", `${base}/topics/${encodeURIComponent(name)}/endpoints`, { endpoints: [] }));
    if (!made) return;
    await topics.again();
    go({ item: `topic:${name}` });
    if (made.got.endpoints.length) showNotice({ text: `There already was a topic ${name}. Nothing in it changed` });
  };
  if (!topics.value) return null;
  return (
    <section className="tk-group">
      <div className="tk-top">
        <h2>
          Topics <small>{known.length || ""}</small>
        </h2>
      </div>
      {known.length > 0 && (
        <ul className="tk-table">
          {known.map((t) => (
            <li key={t.name} data-here={asked.item === `topic:${t.name}` || undefined}>
              <To className="tk-fn" change={{ item: `topic:${t.name}` }}>
                <strong>{t.name}</strong>
                <span>{t.endpoints.length ? `Goes to ${count(t.endpoints.length, "address").replace("addresss", "addresses")}` : "Goes nowhere yet"}</span>
              </To>
            </li>
          ))}
        </ul>
      )}
      {!known.length && <p className="tk-quiet">None yet. A topic sends one message to many addresses.</p>}
      {can.change && (
        <AddLine hint="orders" check={(v) => (known.some((t) => t.name === v) ? "There is one with that name." : named(v))} add={(v) => void add(v)}>
          New topic
        </AddLine>
      )}
    </section>
  );
}

export function OneMessage({ id }: { id: string }) {
  if (id.startsWith("queue:")) return <OneQueue name={id.slice(6)} />;
  if (id.startsWith("topic:")) return <OneTopic name={id.slice(6)} />;
  return <OneLetter id={id} />;
}

const periods: readonly (readonly [number, string])[] = [
  [1000, "a second"],
  [60_000, "a minute"],
  [3_600_000, "an hour"],
  [86_400_000, "a day"],
];
const short = (ms: number) => lasted(ms).replaceAll(" ", "");
function OneQueue({ name }: { name: string }) {
  const { base, act, busy } = useTasks();
  const { can } = useOpenCard();
  const { asked, go } = usePageAddress();
  const queues = useQueues(base);
  const { pause, change } = useQueue();
  const q = queues.value?.find((x) => x.name === name);
  const close = () => go({ item: null });
  const remove = async (q: Queue) => {
    const n = waiting(q);
    if (!(await confirmAction(`Delete ${name}? ${n ? `The ${count(n, "message")} in it ${n === 1 ? "is" : "are"} canceled and not sent. ` : ""}Its limits are gone, and code that sends to it sends without them. This can't be undone.`))) return;
    if (!(await act(name, `${name} wasn't deleted`, () => call("DELETE", `${queueOf(base, name)}${n ? "?force=true" : ""}`)))) return void queues.again();
    go({ item: null, queue: asked.queue === name ? null : asked.queue }, true);
    setKnown<Queue[]>(`${base}/queues`, (all) => all.filter((x) => x.name !== name));
    showNotice({ text: `${name} was deleted` });
  };
  const limits = (q: Queue) => {
    const whole = (n: number | null) => (n == null ? 0 : Math.max(1, Math.round(n)));
    const rate = (limit: number, period_ms: number) => void change(name, { rate: limit ? { limit, period_ms } : null }, { rate: q.rate ?? null });
    return (
      <>
        <div className="tk-edit">
          <dt>At once</dt>
          <dd>
            <Amount label="Messages at once" value={q.parallelism ?? null} unit="messages" onChange={(n) => void change(name, { parallelism: whole(n) }, { parallelism: q.parallelism ?? 0 })} />
          </dd>
        </div>
        <div className="tk-edit">
          <dt>At most</dt>
          <dd className="tk-pair">
            <Amount label="How many go out" value={q.rate?.limit ?? null} unit="" onChange={(n) => rate(whole(n), q.rate?.period_ms ?? 60_000)} />
            {q.rate && <Pick label="In how long" value={q.rate.period_ms} options={periods.some(([p]) => p === q.rate!.period_ms) ? periods : [...periods, [q.rate.period_ms, `in ${lasted(q.rate.period_ms)}`]]} onChange={(p) => rate(q.rate!.limit, p)} />}
          </dd>
        </div>
        <div className="tk-edit">
          <dt>Tries again</dt>
          <dd>
            <TextField name="Tries again" value={q.retries?.toString() ?? ""} placeholder="As the message says" wrong={(v) => (!v || /^\d{1,3}$/.test(v) ? undefined : "A whole number")} save={(v) => void change(name, { retries: v ? Number(v) : null }, { retries: q.retries ?? null })} />
          </dd>
        </div>
        <div className="tk-edit">
          <dt>Waits for an answer</dt>
          <dd>
            <TextField name="Waits for an answer" value={q.timeout_ms ? short(q.timeout_ms) : ""} placeholder="As the message says" wrong={(v) => (!v || /^(\d+(ms|s|m|h))+$/.test(v) ? undefined : "As 30s, 5m or 1h")} save={(v) => void change(name, { timeout: v || null }, { timeout: q.timeout_ms ?? null })} />
          </dd>
        </div>
      </>
    );
  };
  return (
    <Beside title={name} close={close}>
      <div className="tk-one">
        <Heard of={queues} what="this queue">
          {() =>
            !q ? (
              <p className="tk-quiet">It isn&apos;t here any more.</p>
            ) : (
              <>
                <dl className="tk-facts">
                  <Fact name={q.paused ? "Paused, with" : "Holds"}>{depthOf(q)}</Fact>
                  {can.change ? limits(q) : <Fact name="Limits">{limitsOf(q)}</Fact>}
                </dl>
                {can.change && (
                  <>
                    <div className="tk-folds">
                      <Folded title="For a very busy queue" says={`${q.partitions} ${q.partitions === 1 ? "part" : "parts"}`}>
                        <p className="tk-quiet">Above a few hundred messages a second, a queue in parts keeps up. There can be more later, never fewer.</p>
                        <TextField
                          name="Parts"
                          value={String(q.partitions)}
                          wrong={(v) => (/^\d+$/.test(v) && +v >= q.partitions && +v <= 256 ? undefined : `From ${q.partitions} to 256`)}
                          save={(v) => void confirmAction(`Split ${name} into ${v} parts? It can't go back to ${q.partitions}.`, { action: "Split it", danger: false }).then(async (yes) => {
                            if (!yes) return;
                            await act(name, "It wasn't split", () => call("PUT", queueOf(base, name), { partitions: Number(v) }));
                            await queues.again();
                          })}
                        />
                      </Folded>
                    </div>
                    <div className="tk-decide tk-row">
                      <Button disabled={busy === name} onClick={() => void pause(q, !q.paused)}>
                        {q.paused ? <Play /> : <Pause />}
                        {q.paused ? "Resume" : "Pause"}
                      </Button>
                      {can.manage && (
                        <Button data-danger="" disabled={busy === name} onClick={() => void remove(q)}>
                          <Trash2 />
                          Delete
                        </Button>
                      )}
                    </div>
                  </>
                )}
              </>
            )
          }
        </Heard>
      </div>
    </Beside>
  );
}

function OneTopic({ name }: { name: string }) {
  const { base, act, busy, begin } = useTasks();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  const topics = useTopics(base);
  const t = topics.value?.find((x) => x.name === name);
  const path = `${base}/topics/${encodeURIComponent(name)}`;
  const key = "topic:" + name;
  const add = async (typed: string) => {
    const [url, ...as] = typed.split(/\s+/);
    if (await act(key, "It wasn't added", () => call("POST", `${path}/endpoints`, { endpoints: [{ url, ...(as.length && { name: as.join(" ") }) }] }))) await topics.again();
  };
  const drop = async (i: number, shown: string) => {
    const was = t!.endpoints;
    const { id } = was[i];
    if (!(await confirmAction(`Stop sending ${name} to ${shown}? Messages on their way there still go out.`, { action: "Stop sending" }))) return;
    await act(key, "It's still there", async () => {
      // A server from before they had ids takes the whole address, which this page doesn't keep.
      const now = id ? [] : (await callQuiet<Topic>(path)).endpoints;
      if (!id && (now.length !== was.length || now.some((e, n) => e.name !== was[n].name || plain(e.url) !== was[n].url))) throw new Error("Its addresses changed meanwhile. Try again.");
      return call("DELETE", `${path}/endpoints`, { urls: [id ?? now[i].url] });
    });
    await topics.again();
  };
  const remove = async () => {
    if (!(await confirmAction(`Delete ${name}? Code that sends to it gets an error, and its ${count(t!.endpoints.length, "address").replace("addresss", "addresses")} no longer hear of it. This can't be undone.`))) return;
    if (!(await act(key, `${name} wasn't deleted`, () => call("DELETE", path)))) return;
    go({ item: null }, true);
    void topics.again();
    showNotice({ text: `${name} was deleted` });
  };
  return (
    <Beside
      title={name}
      close={() => go({ item: null })}
      actions={
        t &&
        can.change && (
          <Button onClick={() => begin({ ...blank, kind: "message", to: "topic", name })}>
            <Send />
            Send one
          </Button>
        )
      }
    >
      <div className="tk-one">
        <Heard of={topics} what="this topic">
          {() =>
            !t ? (
              <p className="tk-quiet">It isn&apos;t here any more.</p>
            ) : (
              <>
                <div>
                  <h3>Goes to</h3>
                  <Lines>
                    {t.endpoints.map((e, i) => {
                      const shown = endpointsOf(t.endpoints)[i];
                      return (
                        <Line key={e.id ?? shown} remove={can.change ? () => void drop(i, shown) : undefined} label={`Stop sending to ${shown}`}>
                          <b data-wide title={e.url}>
                            {shown}
                          </b>
                          <span className="ls-gap" />
                        </Line>
                      );
                    })}
                  </Lines>
                  {!t.endpoints.length && <p className="tk-quiet">Nowhere yet. What&apos;s sent to it reaches nobody.</p>}
                  {can.change && can.contents && (
                    <AddLine hint="https://example.com/hook" check={(v) => (/^https?:\/\/[^/\s]/.test(v) ? undefined : "An address starts with https:// or http://. A name can follow it.")} add={(v) => void add(v)}>
                      Add an address
                    </AddLine>
                  )}
                </div>
                {t.endpoints.length > 0 && (
                  <Held says="Show the whole addresses" open={async () => (await contentsOf<Topic>(path)).endpoints.map((e, i) => [endpointsOf(t.endpoints)[i] ?? "New", e.url] as const)}>
                    <p className="tk-quiet">What&apos;s after the host can be a key.</p>
                  </Held>
                )}
                <To className="rp-place" change={{ topic: name, item: null }}>
                  Its messages
                </To>
                {can.manage && (
                  <div className="tk-decide">
                    <Button data-danger="" disabled={busy === key} onClick={() => void remove()}>
                      <Trash2 />
                      Delete
                    </Button>
                  </div>
                )}
              </>
            )
          }
        </Heard>
      </div>
    </Beside>
  );
}

const words: Record<MsgState, string> = { pending: "Waiting", active: "On the way", delivered: "Delivered", failed: "Failed", canceled: "Canceled" };
const sizeOf = (n: number) => (n < 1000 ? `${n} B` : n < 1e6 ? `${+(n / 1000).toFixed(1)} kB` : `${+(n / 1e6).toFixed(1)} MB`);
function OneLetter({ id }: { id: string }) {
  const { base, act, busy } = useTasks();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  const letter = useLetter(base, id);
  const l = letter.value;
  const path = `${base}/messages/${encodeURIComponent(id)}`;
  const own = l && l.kind !== "http" && l.kind !== "pull";
  const cancel = async () => {
    if (!(await confirmAction(`Cancel this message? ${l!.cut ? "It isn't sent again. The call before may still be running." : l!.state === "active" ? "It's on its way, so it may still arrive." : "It isn't sent."}`, { action: "Cancel it", keep: "Go back" }))) return;
    if (await act(id, "It wasn't canceled", () => call("DELETE", path))) setKnown<OpenLetter>(path, (was) => ({ ...was, state: "canceled", changed: Date.now() }));
    void letter.again();
  };
  const again = async () => {
    // Canceled, but the call roll cut goes on where it was sent.
    if (l!.still && l!.still > Date.now() && !(await confirmAction(`Send it again now? ${stillOf(l!.still)}`, { action: "Send it now", keep: "Go back", danger: true }))) return;
    if (await act(id, "It wasn't sent again", () => call("POST", `${path}/retry`))) setKnown<OpenLetter>(path, (was) => ({ ...was, state: "pending", tries: 0, due: Date.now(), last: undefined }));
    void letter.again();
  };
  const purge = async () => {
    if (!(await confirmAction("Delete this message for good? What it held and what came back go with it, and it can't be sent again."))) return;
    if (!(await act(id, "It wasn't deleted", () => call("DELETE", `${path}?purge=true`)))) return;
    go({ item: null }, true);
    showNotice({ text: "The message was deleted" });
  };
  const over = l && l.state !== "pending" && l.state !== "active";
  return (
    <Beside
      title={l ? forWhom(l) : "Message"}
      close={() => go({ item: null })}
      actions={
        l &&
        can.change &&
        !own &&
        (l.state === "failed" || l.state === "canceled" ? (
          <Button disabled={busy === id} onClick={() => void again()}>
            <Send />
            Send again
          </Button>
        ) : (
          !over &&
          can.manage && (
            <Button disabled={busy === id} onClick={() => void cancel()}>
              <Ban />
              Cancel
            </Button>
          )
        ))
      }
    >
      <div className="tk-one">
        <Heard of={letter} what="this message">
          {(l) => (
            <>
              <p className="tk-said">
                <i data-is={dot[l.state]} />
                <strong data-bad={l.state === "failed" ? "" : undefined}>{words[l.state]}</strong>
                <span>{l.state === "delivered" ? (l.last ? `in ${lasted(l.last.ms)}` : "") : l.state === "failed" || (l.state === "pending" && !l.cut) ? howOf(l) : ""}</span>
              </p>
              {l.cut ? <p className="tk-quiet">{movedOf(l.due)}</p> : l.held && <p className="tk-quiet">{behindOf(l.held)}</p>}
              {l.log.length > 0 && (
                <ol className="tk-steps">
                  {l.log.map((t, i) => (
                    <li key={i}>
                      <i data-is={t.cut ? "canceled" : t.failed ? "failed" : "completed"} />
                      <strong>{t.cut ? "Cut short" : (t.status ?? "No answer")}</strong>
                      <span>
                        after {lasted(t.ms)}
                        {t.cut ? ", as roll moved to another server" : ""}
                        {t.next && i === l.log.length - 1 && !over ? `, again ${until(t.next)}` : ""}
                      </span>
                      <time>{whenExactly(t.at)}</time>
                    </li>
                  ))}
                </ol>
              )}
              {l.log.at(-1)?.to && <Led to={l.log.at(-1)!.to!} from={l.url} />}
              <Held
                says={l.state === "failed" ? "Show what came back and what it holds" : "Show what it holds"}
                open={async () => {
                  const m = await messageContents(path);
                  const back = m.attempts.map((a) => a.response || a.error);
                  const same = back.length > 1 && new Set(back).size === 1;
                  return [
                    ["Error", back.includes(m.reason) ? undefined : m.reason],
                    ...(same ? [["Every try got back", back[0]] as const] : back.map((b, i) => [`Try ${i + 1} got back`, b] as const)),
                    ["Address", m.url && m.url !== l.url ? m.url : undefined],
                    ["Headers", m.headers?.length ? m.headers.map(([k, v]) => `${k}: ${v}`).join("\n") : undefined],
                    ["Body", m.body ?? m.body_base64],
                    ["Its own id", m.dedup_id],
                    ["Group", m.group],
                    ["Limits shared by", m.flows?.map((f) => f.key).join("\n")],
                    ["Answer goes to", m.callback],
                    ["Failure goes to", m.failure_callback],
                  ];
                }}
              />
              <Facts l={l} />
              {can.manage && over && (
                <div className="tk-decide">
                  <Button data-danger="" disabled={busy === id} onClick={() => void purge()}>
                    <Trash2 />
                    Delete for good
                  </Button>
                </div>
              )}
            </>
          )}
        </Heard>
      </div>
    </Beside>
  );
}
/** Its last try ended somewhere else than where it was sent. */
function Led({ to, from }: { to: string; from?: string }) {
  const { at, says } = ledOf(to, from);
  return (
    <p className="tk-quiet">
      Redirected to <b>{at}</b>. {says}
    </p>
  );
}
function Facts({ l }: { l: OpenLetter }) {
  const limits = l.flows.flatMap((f) => [f.parallelism && `${f.parallelism} at once`, f.rate && rateOf(f.rate)]).filter(Boolean);
  return (
    <dl className="tk-facts">
      {l.url && (
        <Fact name={l.method && l.method !== "POST" ? l.method : "To"}>
          <span title={l.url}>{l.url.replace(/^https?:\/\//, "")}</span>
        </Fact>
      )}
      {l.queue && (
        <Fact name="Queue">
          <To change={{ queue: l.queue }}>{l.queue}</To>
        </Fact>
      )}
      {l.topic && (
        <Fact name="Topic">
          <To change={{ topic: l.topic }}>{l.topic}</To>
        </Fact>
      )}
      {l.label && (
        <Fact name="Label">
          <To change={{ label: l.label }}>{l.label}</To>
        </Fact>
      )}
      {l.run && (
        <Fact name="For a run">
          <To change={{ place: "runs", item: l.run }}>Open it</To>
        </Fact>
      )}
      {l.schedule && (
        <Fact name="Sent by">
          <To change={{ place: "schedules", item: l.schedule }}>A schedule</To>
        </Fact>
      )}
      <Fact name="Came">{whenExactly(l.at)}</Fact>
      {l.state === "pending" && l.due > Date.now() && <Fact name="Goes out">{whenExactly(l.due)}</Fact>}
      <Fact name="Tries">
        {l.tries} of {l.retries + 1}
      </Fact>
      {l.kind === "http" && l.retries > 0 && <Fact name="Between tries">{waitsOf(l.backoff)}</Fact>}
      {l.kept > 0 && <Fact name="Held back">{l.kept === 1 ? "Once" : `${l.kept} times`}</Fact>}
      {l.kind === "http" && <Fact name="Waits for an answer">{lasted(l.timeout)}</Fact>}
      {limits.length > 0 && <Fact name="Shared limits">{limits.join(", ")}</Fact>}
      {l.grouped && <Fact name="In order">After the others of its group</Fact>}
      <Fact name="Size">
        {sizeOf(l.size)}
        {l.type && `, ${l.type}`}
      </Fact>
      {l.callback && <Fact name="Answer goes to">{l.callback.replace(/^https?:\/\//, "")}</Fact>}
      {l.onFailure && <Fact name="Failure goes to">{l.onFailure.replace(/^https?:\/\//, "")}</Fact>}
      <Fact name="Id">
        <CopyId id={l.id} />
      </Fact>
    </dl>
  );
}
