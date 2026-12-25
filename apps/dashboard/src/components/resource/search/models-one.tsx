import { useEffect, useRef, useState, type FormEvent } from "react";
import { SquareTerminal, Trash2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { esJson, type InferenceBinding } from "@/lib/search-api";
import { secretsApi } from "@/lib/secrets-api";
import { agoMs } from "@/lib/time";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { CopyButton } from "../copy";
import { Button } from "../states";
import { writes, type Kept } from "./ask";
import { useSearch, why } from "./data";
import { calledModel, copiesOf, E5, goneSays, itsModel, near, refusedBy, rolls, sentTo, type Endpoint } from "./models";
import { AskFor } from "./models-new";
import { DOES, secretsOf } from "./providers";

const listed = (all: readonly string[]) => (all.length > 1 ? `${all.slice(0, -1).join(", ")} and ${all.at(-1)}` : all[0]);
const json = (v: unknown) => JSON.stringify(v, null, 2);

/** How it's used from an app or in Console. */
function use({ task_type, inference_id: id }: Endpoint) {
  if (/^(text|sparse)_embedding$/.test(task_type)) return `PUT /articles\n${json({ mappings: { properties: { body: { type: "semantic_text", inference_id: id } } } })}\n\nPOST /articles/_search\n${json({ query: { match: { body: "forgot my password" } } })}`;
  if (task_type === "rerank") return `POST /articles/_search\n${json({ retriever: { text_similarity_reranker: { retriever: { standard: { query: { match: { body: "forgot my password" } } } }, field: "body", inference_id: id, inference_text: "forgot my password", rank_window_size: 50 } } })}`;
  if (task_type === "completion") return `PUT /_ingest/pipeline/summaries\n${json({ processors: [{ inference: { model_id: id, input_output: { input_field: "prompt", output_field: "summary" } } }] })}`;
}

/** One model: what it is, its key, a try, how it's used, and its end. */
export function OneModel({ model: m, follows, read, close }: { model: Endpoint; follows?: InferenceBinding; read: () => Promise<void>; close: () => void }) {
  const { cluster: c, write } = useSearch();
  const { go } = usePageAddress();
  const [busy, work] = useState("");
  const [wrong, set] = useState<{ of: string; why: string }>();
  const own = m.inference_id === E5.id;
  const s = m.service_settings ?? {};
  const does = m.task_type;
  const route = `/_inference/${does}/${encodeURIComponent(m.inference_id)}`;
  const code = use(m);
  const run: Run = async (what, act) => {
    const say = (why: string) => set({ of: what, why });
    work(what);
    set(undefined);
    try {
      await act(say);
    } catch (e) {
      say(refusedBy(sentTo(m), why(e)));
    }
    work("");
  };
  const remove = () =>
    run("delete", async (say) => {
      const [used, apps] = await Promise.all([
        esJson<{ indexes?: string[]; pipelines?: string[] }>(c.id, "DELETE", `${route}?dry_run=true`),
        esJson<{ profiles: Kept[] }>(c.id, "GET", "/_roll/chat").then(
          (r) => r.profiles.filter((p) => p.inference_id === m.inference_id).map((p) => p.name),
          () => [],
        ),
      ]);
      const [indexes, pipelines] = [used.indexes ?? [], used.pipelines ?? []];
      if (indexes.length) return say(`${listed(indexes)} can't take or find documents by meaning without it, so it stays. Move the documents to an index with another model first.`);
      if (pipelines.length) return say(`${listed(pipelines)} ${pipelines.length > 1 ? "are pipelines that use" : "is a pipeline that uses"} it, so it stays. Take it out there first.`);
      const copies = follows ? copiesOf(c.branches, follows.bound_at) : c.branches.map((b) => b.name);
      if (!(await confirmAction(goneSays(m.inference_id, apps, copies, !!follows), { action: "Delete", danger: true }))) return;
      await esJson(c.id, "DELETE", route);
      close();
      // Nothing is left that the secret could be passed on to.
      if (follows) await secretsApi(follows.project).deleteSync(follows.sync).catch(() => {});
      await read();
    });
  const facts = (
    [
      ["Does", DOES[does]?.[0] ?? does],
      ["Asked at", sentTo(m)],
      ["Model", itsModel(m)],
      ["Address", typeof s.url === "string" ? s.url : ""],
      ["Resource", typeof s.resource_name === "string" ? s.resource_name : ""],
      ["Dimensions", s.dimensions ?? (rolls(m) ? E5.dims : "")],
      ["At most", (s.rate_limit as { requests_per_minute?: number } | undefined)?.requests_per_minute ? `${(s.rate_limit as { requests_per_minute: number }).requests_per_minute.toLocaleString("en")} requests a minute` : ""],
    ] as const
  ).filter(([, v]) => v !== "");
  return (
    <Beside title={calledModel(m.inference_id)} close={close}>
      <div className="se-apps se-model">
        <dl>
          {facts.map(([k, v]) => (
            <div key={k}>
              <dt>{k}</dt>
              <dd>{String(v)}</dd>
            </div>
          ))}
        </dl>
        {rolls(m) ? <p>It knows about a hundred languages. Texts stay on roll&apos;s servers, and it costs what it computes, which is part of this month&apos;s spend.</p> : <Key model={m} follows={follows} route={route} busy={busy} run={run} read={read} wrong={wrong && wrong.of !== "delete" ? wrong.why : ""} />}
        <Try model={m} />
        <section>
          <h3>Use it</h3>
          {does === "chat_completion" ? (
            <div>
              <Button onClick={() => go({ item: "chat", index: null })}>Ask an index with it</Button>
            </div>
          ) : (
            code && (
              <>
                <pre tabIndex={0}>{code}</pre>
                <div>
                  <CopyButton text={code} label="Copy" />
                  <Button onClick={() => write(code)}>
                    <SquareTerminal />
                    Open in Console
                  </Button>
                </div>
                {own && <p>Name it like this in the field. A field that names no model gets this one too.</p>}
              </>
            )
          )}
        </section>
        {!own && (
          <footer>
            {wrong?.of === "delete" && (
              <p role="alert" ref={(p) => p?.parentElement?.scrollIntoView({ block: "nearest" })}>
                {wrong.why}
              </p>
            )}
            <Button disabled={!!busy} onClick={() => void remove()}>
              <Trash2 />
              {busy === "delete" ? "Looking what uses it" : "Delete it"}
            </Button>
          </footer>
        )}
      </div>
    </Beside>
  );
}

type Run = (what: string, act: (say: (why: string) => void) => Promise<unknown>) => Promise<void>;
/** Where its key comes from, and how it gets a new one. */
function Key({ model: m, follows: f, route, busy, run, read, wrong }: { model: Endpoint; follows?: InferenceBinding; route: string; busy: string; run: Run; read: () => Promise<void>; wrong: string }) {
  const { cluster: c } = useSearch();
  const [open, show] = useState<boolean>();
  const [said, tell] = useState("");
  const asks = secretsOf(m.service);
  const change = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const form = new FormData(e.currentTarget);
    const given = asks.map((a) => [a.key, String(form.get(a.key) ?? "").trim()] as const).filter(([, v]) => v);
    if (!given.length) return;
    await run("key", async () => {
      await esJson(c.id, "PUT", `${route}/_update`, { service_settings: Object.fromEntries(given) });
      show(false);
      tell("It has the new key.");
    });
  };
  return (
    <section>
      <h3>Its key</h3>
      {f ? (
        <>
          <p>
            Follows <b>{f.key}</b>
            {` of ${f.environment}${f.path === "/" ? "" : f.path} in roll secrets, so it gets a new value by itself.${f.last_synced_at ? ` Last passed on ${agoMs(f.last_synced_at)}.` : ""}`}
          </p>
          {f.status === "error" && <p role="alert">{f.error ?? "The last value didn't get here."}</p>}
          <div>
            <Button
              disabled={!!busy}
              onClick={() =>
                void run("again", async () => {
                  await secretsApi(f.project).runSync(f.sync);
                  // It's put in a line there, and gone out of it in a moment.
                  await new Promise((r) => setTimeout(r, 1500));
                  await read();
                })
              }
            >
              {busy === "again" ? "Passing it on" : "Pass it on again"}
            </Button>
          </div>
        </>
      ) : open ? (
        <form className="se-apps" onSubmit={change} onKeyDown={(e) => e.key === "Escape" && !e.defaultPrevented && (e.preventDefault(), show(false))}>
          <AskFor all={asks} first />
          <div>
            <Button type="submit" data-main disabled={!!busy}>
              {busy === "key" ? "Trying it" : "Change it"}
            </Button>
            <Button type="button" onClick={() => show(false)}>
              Cancel
            </Button>
          </div>
          <p>The model is asked with it first. If it&apos;s refused, the old one stays.</p>
        </form>
      ) : (
        <>
          <p role="status">{said || "It was typed in and is sealed. Nobody can read it again."}</p>
          {asks.length > 0 && (
            <div>
              <Button autoFocus={open === false} onClick={() => (tell(""), show(true))}>{asks.length > 1 ? "Change its keys" : "Change its key"}</Button>
            </div>
          )}
        </>
      )}
      {wrong && <p role="alert">{wrong}</p>}
    </section>
  );
}

const SAMPLES = { asked: "I forgot my password", texts: "Reset it from the sign-in page\nOrders arrive within three days\nWe're closed on Sundays" };
/** A question to it, as it would be asked. Texts are compared, and a model that writes answers. */
function Try({ model: m }: { model: Endpoint }) {
  const { cluster: c } = useSearch();
  const orders = /embedding$|^rerank$/.test(m.task_type);
  const writing = m.task_type === "chat_completion" || m.task_type === "completion";
  const [asked, ask] = useState(orders ? SAMPLES.asked : "Say hello in three languages");
  const [texts, put] = useState(SAMPLES.texts);
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const [answer, hear] = useState("");
  const [order, sort] = useState<{ text: string; score: number }[]>();
  const running = useRef<AbortController | null>(null);
  useEffect(() => () => running.current?.abort(), []);
  if (!orders && !writing) return null;
  const run = async (e: FormEvent) => {
    e.preventDefault();
    if (busy || !asked.trim()) return;
    const stop = (running.current = new AbortController());
    work(true);
    say("");
    hear("");
    sort(undefined);
    try {
      const route = `/_inference/${m.task_type}/${encodeURIComponent(m.inference_id)}`;
      if (m.task_type === "chat_completion") await writes(c.id, m.inference_id, [{ role: "user", content: asked.trim() }], stop.signal, (t) => "text" in t && hear((was) => was + t.text));
      else if (m.task_type === "completion") hear((await esJson<{ completion?: { result: string }[] }>(c.id, "POST", route, { input: asked.trim() })).completion?.[0]?.result ?? "");
      else {
        const all = texts.split("\n").map((t) => t.trim()).filter(Boolean);
        if (!all.length) throw new Error("Give it a text or two to put in order.");
        const said = await esJson<Parameters<typeof near>[1]>(c.id, "POST", route, m.task_type === "rerank" ? { query: asked.trim(), input: all } : { input: [asked.trim(), ...all] });
        if (!stop.signal.aborted) sort(near(m.task_type, said).map((n) => ({ text: all[n.at] ?? "", score: n.score })));
      }
    } catch (e) {
      if (!stop.signal.aborted) say(refusedBy(sentTo(m), why(e)));
    }
    if (!stop.signal.aborted) work(false);
  };
  return (
    <section>
      <h3>Try it</h3>
      <form className="se-apps" onSubmit={run}>
        <label>
          {orders ? "What somebody types" : "What you ask it"}
          <input className="ls-text" data-words="" value={asked} onChange={(e) => ask(e.target.value)} />
        </label>
        {orders && (
          <label>
            Texts, one on each line
            <textarea className="ls-text" data-words="" rows={3} value={texts} onChange={(e) => (put(e.target.value), sort(undefined))} />
          </label>
        )}
        <div>
          <Button type="submit" disabled={busy || !asked.trim()}>
            {busy ? "Asking it" : orders ? "See which fits best" : "Ask it"}
          </Button>
        </div>
      </form>
      {wrong && <p role="alert">{wrong}</p>}
      <div className="se-tried" aria-live="polite">
        {answer && <p>{answer}</p>}
        {order && (
          <ol>
            {order.map((o, i) => (
              <li key={i}>
                <span>{o.text}</span>
                <small>{o.score.toFixed(2)}</small>
              </li>
            ))}
          </ol>
        )}
      </div>
    </section>
  );
}
