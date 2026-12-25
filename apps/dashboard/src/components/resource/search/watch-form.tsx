import { useEffect, useMemo, useState, type FormEvent } from "react";
import { ChevronRight } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { esJson } from "@/lib/search-api";
import { dateFields, viewFields } from "@/lib/search-discover";
import { Pick } from "../settings";
import { Button } from "../states";
import { useIndexes, useSearch, why } from "./data";
import { gathered } from "./indexes";
import { NamesField } from "./names-field";
import { Line } from "./snapshot-new";
import { patterns, reached } from "./snapshots";
import { KINDS, lookOf, secondsOf, watchBody, watchWrong, type Kind, type Row, type Typed } from "./watches";
import { forget, useTyped } from "./typed";

const enc = encodeURIComponent;
const OFTEN: readonly (readonly [string, string])[] = [
  ["1m", "Minute"],
  ["5m", "5 minutes"],
  ["15m", "15 minutes"],
  ["1h", "Hour"],
  ["1d", "Day"],
];
const AGAIN: readonly (readonly [string, string])[] = [
  ["1h", "Once an hour"],
  ["1d", "Once a day"],
  ["", "Every time it looks"],
];
/** One the form's list doesn't have stays what it is. */
const withOwn = (all: typeof OFTEN, value: string) => (all.some(([v]) => v === value) ? all : [[value, value] as const, ...all]);

export function NewWatch({ kind, choose, others, made }: { kind: string; choose: (kind: Kind) => void; others: readonly string[]; made: (id: string) => Promise<void> }) {
  const { write } = useSearch();
  if (!(kind in KINDS))
    return (
      <div className="se-tools se-begins">
        <section>
          <h2>What are you waiting for?</h2>
          {Object.entries(KINDS).map(([k, { name, says }]) => (
            <button key={k} onClick={() => choose(k as Kind)}>
              <strong>{name}</strong>
              <span>{says}</span>
              <ChevronRight />
            </button>
          ))}
          <button
            onClick={() =>
              write(
                `PUT /_watcher/watch/my-watch\n${JSON.stringify({ trigger: { schedule: { interval: "10m" } }, input: { search: { request: { indices: ["products"], rest_total_hits_as_int: true, body: { size: 0, query: { match_all: {} } } } } }, condition: { compare: { "ctx.payload.hits.total": { gt: 0 } } }, actions: { tell: { webhook: { method: "post", url: "https://example.com/hook", body: "{{ctx.payload.hits.total}} found" } } } }, null, 2)}`,
              )
            }
          >
            <strong>Something else</strong>
            <span>With all the engine&apos;s own conditions and actions. Opens Console</span>
            <ChevronRight />
          </button>
        </section>
      </div>
    );
  return (
    <div className="se-feed">
      <div>
        <h2>{KINDS[kind as Kind].name}</h2>
        <Form key={kind} kind={kind as Kind} others={others} done={made} />
      </div>
    </div>
  );
}

/** Which dates the documents of these have. Asked a moment after somebody stopped typing. */
function useDates(list: readonly string[]) {
  const { cluster: c } = useSearch();
  const [found, set] = useState<{ of: string; dates: string[] }>();
  const of = list.join(",");
  useEffect(() => {
    if (!of) return;
    let here = true;
    const t = setTimeout(() => {
      esJson(c.id, "GET", `/${of.split(",").map(enc).join(",")}/_field_caps?fields=*&ignore_unavailable=true&allow_no_indices=true`).then(
        (r) => here && set({ of, dates: dateFields(viewFields(r)) }),
        // It isn't known, which isn't the same as none.
        () => here && set(undefined),
      );
    }, 500);
    return () => {
      here = false;
      clearTimeout(t);
    };
  }, [c.id, of]);
  return found?.of === of ? found.dates : undefined;
}

export function Form({ kind, was, held, others, done, close }: { kind: Kind; was?: Typed; /** The one it changes, as it was read. */ held?: Row; others: readonly string[]; done: (id: string) => Promise<void> | void; close?: () => void }) {
  const { cluster: c } = useSearch();
  const indexes = useIndexes(c).value;
  const fresh = was ? undefined : `watch ${kind}`;
  // Whoever has a webhook's address can write there, so it's typed again.
  const [t, set] = useTyped<Typed>(c.id, fresh, "all", () => was ?? { id: "", kind, of: [], by: "", words: "", more: kind === "errors" ? 10 : 0, per: kind === "errors" ? "5m" : "1h", again: "1h", to: "" }, (t) => ({ ...t, to: "" }));
  const [which, take] = useTyped(c.id, fresh, "of", () => t.of.join(", "));
  const [busy, work] = useState("");
  const [wrong, say] = useState("");
  const [said, tell] = useState("");
  const change = (more: Partial<Typed>) => {
    set({ ...t, ...more });
    say("");
    tell("");
  };
  const own = useMemo(() => gathered(indexes ?? []).filter((h) => !h.system).map((h) => h.name).sort(), [indexes]);
  const list = patterns(which);
  const now = list.length ? reached(list, own) : [];
  const dates = useDates(now.length ? list : []);
  const by = !dates || dates.includes(t.by) ? t.by || (now.length ? "" : "@timestamp") : (dates.find((d) => d === "@timestamp") ?? dates[0] ?? "");
  const address = (held?.watch.actions as Record<string, { webhook?: { host?: string } }> | undefined) ?? {};
  const host = (address.tell ?? address.notify)?.webhook?.host;
  const typed = (): Typed => ({ ...t, id: t.id.trim(), of: list, by, more: Math.max(0, Math.floor(t.more || 0)) });
  const checked = () => {
    if (now.length && !dates) return "Reading which dates these have. Try again in a moment.";
    return "";
  };
  const attempt = async () => {
    const next = typed();
    const no = checked() || watchWrong({ ...next, id: next.id || "new" }, []);
    if (no) return say(no);
    work("try");
    say("");
    tell("");
    try {
      const { watch_record: r } = await esJson<{ watch_record: object }>(c.id, "POST", "/_watcher/watch/_execute", { watch: watchBody({ ...next, to: "" }), action_modes: { _all: "simulate" } });
      const is = lookOf("", r, []);
      if (is.bad) say(is.says);
      else tell(`${is.found ? `${is.found.toLocaleString("en")} found` : "None found"} just now, so ${is.met ? (next.to || host ? "it would tell you" : "it would say so here") : "it would stay quiet"}.`);
    } catch (e) {
      say(why(e));
    }
    work("");
  };
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (busy) return;
    const next = typed();
    const no = checked() || watchWrong(next, others);
    if (no) return say(no);
    work("save");
    say("");
    tell("");
    const path = `/_watcher/watch/${enc(next.id)}`;
    try {
      let to = "";
      if (held) {
        // Every look counts as a change of it, so it's read once more: the address it keeps is only kept by saying which one was changed.
        const r = await esJson<Row & { _seq_no: number }>(c.id, "GET", path);
        if (JSON.stringify(r.watch) !== JSON.stringify(held.watch) && !(await confirmAction(`${next.id} was changed since you opened it. Save yours over it?`, { action: "Save mine", danger: true }))) return work("");
        to = `?if_seq_no=${r._seq_no}&if_primary_term=1${r.status.state?.active === false ? "&active=false" : ""}`;
      }
      await esJson(c.id, "PUT", path + to, watchBody(next, held?.watch));
      if (fresh) forget(c.id, fresh);
      await done(next.id);
    } catch (e) {
      say(why(e));
      work("");
    }
  };
  const often = secondsOf(t.per);
  const idle = c.idle_timeout_s;
  return (
    <form className="se-apps se-model" onSubmit={submit}>
      {!was && (
        <label>
          Name
          <input className="ls-text" value={t.id} placeholder={kind === "errors" ? "log-errors" : "no-new-orders"} autoFocus spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => change({ id: e.target.value.toLowerCase().replace(/\s+/g, "-") })} />
        </label>
      )}
      <label>
        Which indexes to look in
        <NamesField
          label="Which indexes to look in"
          name="of"
          value={which}
          names={own}
          placeholder="logs-*"
          set={(text) => {
            take(text);
            change({});
          }}
        />
        {list.length > 0 && indexes && now.join() !== list.join() && <small>{now.length ? `Now that's ${now.slice(0, 4).join(", ")}${now.length > 4 ? ` and ${now.length - 4} more` : ""}.` : "None is called that now."}</small>}
      </label>
      {dates && dates.length > 1 && (
        <Line name="By the date in">
          <Pick label="By the date in" value={by} options={dates.map((d) => [d, d] as const)} onChange={(by) => change({ by })} />
        </Line>
      )}
      {dates && !dates.length && <p role="alert">None of these has a date, so there&apos;s no telling what&apos;s new.</p>}
      {kind === "errors" && (
        <>
          <label>
            <span>
              What they have to match<small> empty means every document</small>
            </span>
            <input className="ls-text" name="words" value={t.words} placeholder="level:error" spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => change({ words: e.target.value })} />
            <small>For example level:error AND service:checkout</small>
          </label>
          <label className="se-more">
            Tell me when there are more than
            <input className="ls-text se-count" name="more" inputMode="numeric" value={t.more} onChange={(e) => change({ more: Number(e.target.value.replace(/\D/g, "").slice(0, 12)) })} />
          </label>
        </>
      )}
      <Line name={kind === "errors" ? "Looks every" : "When nothing came for"}>
        <Pick label="How often" value={t.per} options={withOwn(OFTEN, t.per)} onChange={(per) => change({ per })} />
      </Line>
      <p>
        {kind === "errors" ? "Each time it counts what came since the look before." : "It looks that often."}
        {often > 0 && idle > 0 && (often <= idle ? " That's no longer than the cluster takes to fall asleep, so it hardly sleeps any more, and awake time is paid for." : " A sleeping cluster is woken for each look.")}
      </p>
      <label>
        <span>
          Where to tell you<small>{host ? ` empty leaves it at ${host}` : " empty means only here"}</small>
        </span>
        <input className="ls-text" name="to" type="url" value={t.to} placeholder="https://hooks.slack.com/services/…" spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => change({ to: e.target.value })} />
        <small>A webhook of Slack, Discord or your own app. It&apos;s kept sealed and not shown again.</small>
      </label>
      {(t.to || host) && (
        <Line name="While it goes on">
          <Pick label="While it goes on" value={t.again} options={withOwn(AGAIN, t.again)} onChange={(again) => change({ again })} />
        </Line>
      )}
      {wrong && <p role="alert">{wrong}</p>}
      {said && <p role="status">{said}</p>}
      <div>
        <Button type="submit" data-main disabled={!!busy}>
          {busy === "save" ? "Saving" : was ? "Save" : "Make it"}
        </Button>
        <Button disabled={!!busy} onClick={() => void attempt()}>
          {busy === "try" ? "Looking" : "Try it now"}
        </Button>
        {close && (
          <Button disabled={!!busy} onClick={close}>
            Cancel
          </Button>
        )}
      </div>
    </form>
  );
}
