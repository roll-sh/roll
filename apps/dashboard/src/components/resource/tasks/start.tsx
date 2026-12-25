import { useContext, useEffect, useId, useRef, useState, type ReactNode } from "react";
import { Play } from "lucide-react";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import { Looking } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { call } from "@/lib/roll-api";
import type { Published, ScheduleContents } from "@/lib/tasks-api";
import { usePageAddress } from "../address";
import { Choice } from "../settings";
import { Button } from "../states";
import { useTasks, type Fn } from "./data";
import { Choose } from "./pick";
import { startOf, whyOf } from "./words";

/** What somebody is about to start. It's typed here, sent, and kept nowhere. */
export type Draft = {
  kind: "function" | "event" | "message";
  fn: string;
  event: string;
  data: string;
  /** A second event with the same one is left out. */
  id: string;
  to: "url" | "topic" | "queue";
  name: string;
  method: string;
  queue: string;
  body: string;
  delay: string;
  retries: string;
};
export const blank: Draft = { kind: "function", fn: "", event: "", data: "", id: "", to: "url", name: "", method: "POST", queue: "", body: "", delay: "", retries: "" };

function parsed(text: string, what: string) {
  if (!text.trim()) return undefined;
  try {
    return JSON.parse(text) as unknown;
  } catch (e) {
    throw new Error(`${what} isn't JSON. ${e instanceof Error ? e.message.replace(/^.*?: /, "") : ""}`);
  }
}
/** As the server takes it, or an error that says what's missing. */
export function sentOf(d: Draft) {
  if (d.kind === "function") {
    if (!d.fn) throw new Error("Choose a function.");
    return { function: d.fn, data: parsed(d.data, "The data") };
  }
  if (d.kind === "event") {
    if (!d.event.trim()) throw new Error("Say the event's name.");
    return { event: { name: d.event.trim(), data: parsed(d.data, "The data") ?? {} } };
  }
  const name = d.name.trim();
  if (!name) throw new Error(d.to === "url" ? "Say the address." : `Say the ${d.to}'s name.`);
  if (d.to === "url" && !/^https?:\/\/[^/]/.test(name)) throw new Error("An address starts with https:// or http://.");
  // JSON when it reads as that, else as it was typed.
  let body: unknown = d.body || undefined;
  try {
    body = d.body.trim() ? JSON.parse(d.body) : undefined;
  } catch {
    // Text.
  }
  const retries = d.retries.trim() ? Number(d.retries) : undefined;
  if (retries !== undefined && !(Number.isInteger(retries) && retries >= 0)) throw new Error("How often it's tried again is a whole number.");
  return { publish: { [d.to]: name, ...(d.to === "url" && d.queue.trim() && { queue: d.queue.trim() }), ...(d.to !== "queue" && d.method !== "POST" && { method: d.method }), body, delay: d.delay.trim() || undefined, retries } };
}

type Target = ScheduleContents["target"];
/** What a schedule sends now, as the form shows it. What has no field of its own, as headers, isn't in it. */
export function draftOf(t: Target): Draft {
  if (t.type === "function") return { ...blank, fn: t.function_id };
  if (t.type === "event") return { ...blank, kind: "event", event: t.name, data: t.data == null ? "" : JSON.stringify(t.data, null, 2) };
  const r = t.request, to = r.url ? "url" : r.topic ? "topic" : "queue";
  const body = r.body === undefined ? "" : typeof r.body === "string" ? r.body : JSON.stringify(r.body, null, 2);
  return { ...blank, kind: "message", to, name: r[to] ?? "", method: r.method ?? "POST", queue: to === "url" ? (r.queue ?? "") : "", body, delay: r.delay?.toString() ?? "", retries: r.retries?.toString() ?? "" };
}
/** The same kind of thing to the same kind of place: what isn't typed stays. */
export const stays = (t: Target, d: Draft) => (t.type === "publish" ? d.kind === "message" && draftOf(t).to === d.to : t.type === d.kind);
/** What `t` becomes: only what was typed changes, and what the form can't show stays, as headers or a body that isn't text. */
export function changedOf(t: Target, d: Draft) {
  const to = sentOf(d), was = draftOf(t);
  if (!stays(t, d)) return to;
  if (t.type === "event" && to.event && d.data === was.data) return { event: { name: to.event.name, data: t.data ?? {} } };
  if (t.type !== "publish" || !to.publish) return to;
  const typed: Record<string, unknown> = to.publish, next: Record<string, unknown> = { ...t.request };
  for (const [field, key] of [["name", d.to], ["method", "method"], ["queue", "queue"], ["body", "body"], ["delay", "delay"], ["retries", "retries"]] as const) if (d[field] !== was[field]) next[key] = typed[key];
  if (d.body !== was.body && t.request.body_base64 !== undefined) {
    delete next.body_base64;
    // It said what the old one was.
    delete next.content_type;
  }
  return { publish: next };
}
/** A schedule's target, as an update puts it back. */
export const backTo = (t: Target) => (t.type === "function" ? { function: t.function_id } : t.type === "event" ? { event: { name: t.name, data: t.data ?? {} } } : { publish: t.request });

export const Field = ({ name, hint, children }: { name: string; hint?: ReactNode; children: ReactNode }) => (
  <label className="tk-field">
    <span>{name}</span>
    {children}
    {hint && <small>{hint}</small>}
  </label>
);
/** What it starts: a function, an event, or a message to somewhere. `later`: by a schedule, which gives a function nothing. */
export function What({ draft: d, set, later, binary }: { draft: Draft; set: (d: Draft) => void; later?: boolean; /** Its body now isn't text. */ binary?: boolean }) {
  const { fns } = useTasks();
  const names = useId();
  const put = (to: Partial<Draft>) => set({ ...d, ...to });
  const text = (key: "event" | "name" | "queue" | "delay" | "retries" | "id", more: React.ComponentProps<"input"> = {}) => <input className="ls-text" value={d[key]} onChange={(e) => put({ [key]: e.target.value })} autoComplete="off" spellCheck={false} {...more} />;
  const area = (key: "data" | "body", placeholder: string) => <textarea className="tk-area" rows={4} value={d[key]} onChange={(e) => put({ [key]: e.target.value })} placeholder={placeholder} spellCheck={false} />;
  return (
    <>
      <Choice label="What to start" value={d.kind} options={[["function", "Function"], ["event", "Event"], ["message", "Message"]]} onChange={(kind) => put({ kind })} />
      {d.kind === "function" && (
        <>
          <div className="tk-field">
            <span>Function</span>
            <Choose items={fns.map((f: Fn) => ({ id: f.id, says: startOf(f) }))} value={d.fn || undefined} label="Choose one" what="functions" pick={(fn) => put({ fn })} />
          </div>
          {!later && <Field name="Data">{area("data", "JSON, or nothing")}</Field>}
        </>
      )}
      {d.kind === "event" && (
        <>
          <Field name="Name" hint={d.event && fns.some((f) => f.triggers.some((t) => t.event === d.event.trim())) ? `Starts ${fns.filter((f) => f.triggers.some((t) => t.event === d.event.trim())).map((f) => f.id).join(", ")}` : undefined}>
            {text("event", { placeholder: "user.created", list: names })}
          </Field>
          <datalist id={names}>
            {[...new Set(fns.flatMap((f) => f.triggers.flatMap((t) => t.event ?? [])))].map((n) => (
              <option key={n} value={n} />
            ))}
          </datalist>
          <Field name="Data">{area("data", "JSON, or nothing")}</Field>
          {!later && (
            <Field name="Id" hint="A second event with the same id is left out for a day.">
              {text("id", { placeholder: "None" })}
            </Field>
          )}
        </>
      )}
      {d.kind === "message" && (
        <>
          <Choice label="Where to" value={d.to} options={[["url", "Address"], ["topic", "Topic"], ["queue", "Queue"]]} onChange={(to) => put({ to, name: "" })} />
          <Field name={d.to === "url" ? "Address" : d.to === "topic" ? "Topic" : "Queue"} hint={d.to === "topic" ? "Every address of the topic gets one." : d.to === "queue" ? "It waits there until somebody takes it." : undefined}>
            {text("name", { placeholder: d.to === "url" ? "https://example.com/hook" : d.to === "topic" ? "orders" : "emails" })}
          </Field>
          {d.to !== "queue" && (
            <div className="tk-field">
              <span>Method</span>
              <Choice label="Method" value={d.method} options={["POST", "GET", "PUT", "DELETE"].map((m) => [m, m] as const)} onChange={(method) => put({ method })} />
            </div>
          )}
          <Field name="Body" hint={binary && !d.body && "Its body isn't text, so it can't be shown. It stays while this is empty."}>
            {area("body", "JSON or text, or nothing")}
          </Field>
          <div className="tk-fields">
            {d.to === "url" && <Field name="Queue">{text("queue", { placeholder: "None" })}</Field>}
            <Field name="Waits first">{text("delay", { placeholder: "10m" })}</Field>
            <Field name="Tries again">{text("retries", { placeholder: "3", inputMode: "numeric" })}</Field>
          </div>
        </>
      )}
    </>
  );
}

/** The page's own button. It opens with what somebody asked for: a function's page, a topic's, ⌘K. */
export function Run({ asked, ask }: { asked: Draft | null; ask: (d: Draft | null) => void }) {
  const { base, latest } = useTasks();
  const { go } = usePageAddress();
  const [draft, set] = useState<Draft>(blank);
  const [busy, work] = useState(false);
  const [wrong, say] = useState<string>();
  const look = useContext(Looking);
  const form = useRef<HTMLFormElement>(null);
  useEffect(() => {
    if (asked) set(asked);
  }, [asked]);
  useEffect(() => look.subscribe(() => !look.now && set(blank)), [look]);
  const send = async () => {
    say(undefined);
    try {
      const what = sentOf(draft);
      work(true);
      if (what.function) {
        const { run_id } = await call<{ run_id: string }>("POST", `${base}/functions/${encodeURIComponent(what.function)}/invoke`, { data: what.data ?? null });
        go({ place: "runs", item: run_id });
      } else if (what.event) {
        const { ids } = await call<{ ids: string[] }>("POST", `${base}/events`, { ...what.event, id: draft.id.trim() || undefined });
        go({ place: "events", item: ids[0] ?? null });
        showNotice({ text: `${what.event.name} was sent` });
      } else {
        const { message_id, messages } = await call<Published>("POST", `${base}/publish`, what.publish);
        go({ place: "messages", item: messages.length > 1 ? null : (messages[0]?.message_id ?? message_id) });
        if (messages.length > 1) showNotice({ text: `Sent to ${messages.length} addresses` });
      }
      ask(null);
      set({ ...blank, kind: draft.kind });
      void latest.again();
    } catch (e) {
      say(whyOf(e));
    } finally {
      work(false);
    }
  };
  return (
    <Popover
      open={!!asked}
      onOpenChange={(open) => {
        ask(open ? draft : null);
        say(undefined);
      }}
    >
      <PopoverTrigger className="rp-button" data-main="">
        <Play />
        Run
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={10} className="tk-pop" initialFocus={() => form.current?.querySelector<HTMLElement>(".tk-field :is(input, textarea, button)") ?? form.current}>
        <form
          ref={form}
          className="tk-form"
          onSubmit={(e) => {
            e.preventDefault();
            void send();
          }}
          onChange={() => say(undefined)}
        >
          <PopoverTitle render={<h2 />}>{draft.kind === "function" ? "Run a function" : draft.kind === "event" ? "Send an event" : "Send a message"}</PopoverTitle>
          <What draft={draft} set={set} />
          {wrong && (
            <p role="alert" data-bad="">
              {wrong}
            </p>
          )}
          <Button type="submit" data-main="" disabled={busy}>
            {busy ? "One moment…" : draft.kind === "function" ? "Run it" : "Send it"}
          </Button>
        </form>
      </PopoverPopup>
    </Popover>
  );
}
