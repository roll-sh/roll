import { useId, useMemo, useState } from "react";
import { Check, ChevronRight, Copy, SendHorizontal } from "lucide-react";
import { appsApi, type SentAnswer } from "@/lib/apps-api";
import { parseHeaders, type FunctionFile } from "@/lib/apps-function";
import { useDraft } from "@/lib/drafts";
import { toDo, withReauth } from "@/lib/reauth";
import { Refused } from "../settings";
import { Button } from "../states";
import { useCopied } from "../top-row";
import { bodyOf, printedError } from "./code-model";
import { wordsOf } from "./code-words";
import type { Desk } from "./desk";
import { time } from "./figures";
import { useLines } from "./log-data";
import { useWait } from "./settings-parts";
import { envName, sentence } from "./words";

const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
type Ask = { method: string; path: string; headers: string; body: string };
const first: Ask = { method: "GET", path: "/", headers: "", body: "" };
const none = {};

/** A request to what's live, and its answer beside the code. Nothing is sent until somebody says so. */
export function TryIt({ desk, files, coming }: { desk: Desk; files: readonly FunctionFile[]; /** The version somebody waits for isn't live yet. */ coming: boolean }) {
  const { app } = desk;
  const env = app.env.value!;
  const [ask, set] = useDraft<Ask>("try:" + app.at, () => first);
  const [more, open] = useState(false);
  const [got, keep] = useState<{ answer: SentAnswer; at: number; by?: string }>();
  const { busy, no, run } = useWait();
  const id = useId();
  const bodied = ask.method !== "GET" && ask.method !== "HEAD";
  const send = () => {
    const headers = parseHeaders(ask.headers);
    if (typeof headers === "string") open(true);
    void run(async () => {
      if (typeof headers === "string") throw new Error(`${headers}, as in Content-Type: application/json`);
      const path = ask.path.trim();
      const at = Date.now();
      const answer = await toDo(`Send a request to ${envName(app.name)}`, () => withReauth(() => appsApi.sendRequest(app.id, app.name, { method: ask.method, path: path.startsWith("/") ? path : "/" + path, headers, body: bodied && ask.body ? ask.body : undefined })));
      keep({ answer, at, by: env.active?.id });
    });
  };
  const asleep = env.state === "stopped" || env.state === "suspended";
  if (!env.active) return <aside className="fn-try" aria-label="Try it"><h2>Try it</h2><p className="ap-none">Deploy it, and send it a request here.</p></aside>;
  return (
    <aside className="fn-try" aria-label="Try it">
      <h2>Try it</h2>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (!busy) send();
        }}
      >
        <div className="fn-ask">
          <select aria-label="Method" value={ask.method} onChange={(e) => set({ ...ask, method: e.target.value })}>
            {METHODS.map((m) => (
              <option key={m}>{m}</option>
            ))}
          </select>
          <input aria-label="Path" value={ask.path} onChange={(e) => set({ ...ask, path: e.target.value })} placeholder="/" autoComplete="off" autoCapitalize="off" spellCheck={false} />
          <Button type="submit" data-main="" disabled={busy}>
            <SendHorizontal />
            {busy ? (asleep ? "Waking…" : "Sending…") : "Send"}
          </Button>
        </div>
        <button type="button" className="fn-more" aria-expanded={more} aria-controls={id} onClick={() => open(!more)}>
          <ChevronRight />
          {bodied ? "Headers and body" : "Headers"}
        </button>
        {more && (
          <div id={id} className="fn-fields">
            <textarea aria-label="Headers" value={ask.headers} onChange={(e) => set({ ...ask, headers: e.target.value })} rows={3} placeholder="Content-Type: application/json" spellCheck={false} autoCapitalize="off" />
            {bodied && <textarea aria-label="Body" value={ask.body} onChange={(e) => set({ ...ask, body: e.target.value })} rows={5} placeholder={'{ "hello": "world" }'} spellCheck={false} autoCapitalize="off" />}
          </div>
        )}
      </form>
      {no ? (
        <Refused {...no} />
      ) : got ? (
        <Answer key={got.at} desk={desk} files={files} {...got} old={!coming && !!env.active && got.by !== env.active.id} />
      ) : (
        <p className="ap-none">
          {coming ? "The version before answers until yours is live." : asleep ? "It's asleep. A request wakes it." : `It goes to what's live in ${envName(app.name)}, as any other request does.`}
        </p>
      )}
    </aside>
  );
}

function Answer({ desk, files, answer, at, old }: { desk: Desk; files: readonly FunctionFile[]; answer: SentAnswer; at: number; /** Another version is live since. */ old: boolean }) {
  const body = useMemo(() => bodyOf(answer), [answer]);
  const words = useMemo(() => wordsOf(body.text, body.is === "json" ? "a.json" : ""), [body]);
  const [heads, show] = useState(false);
  const [copied, copy] = useCopied();
  const names = Object.keys(answer.headers);
  return (
    <div className="fn-answer" role="status">
      <header>
        <b data-bad={answer.status >= 400 || undefined}>{answer.status}</b>
        <span>{time(answer.took_ms)}</span>
        {!!names.length && (
          <button type="button" className="fn-more" aria-expanded={heads} onClick={() => show(!heads)}>
            <ChevronRight />
            {names.length === 1 ? "1 header" : `${names.length} headers`}
          </button>
        )}
        {body.text && (
          <button type="button" className="fn-copy" aria-label={copied ? "Copied" : "Copy the answer"} title={copied ? "Copied" : "Copy the answer"} onClick={() => copy(answer.body)}>
            {copied ? <Check /> : <Copy />}
          </button>
        )}
      </header>
      {old && <p className="fn-old">From the version before.</p>}
      {heads && (
        <dl>
          {names.map((n) => (
            <div key={n}>
              <dt>{n}</dt>
              <dd>{answer.headers[n]}</dd>
            </div>
          ))}
        </dl>
      )}
      {body.text ? (
        <pre tabIndex={0} aria-label="The answer">
          {words.map((w) => (
            <span key={w.from} className={w.look}>
              {w.text}
            </span>
          ))}
        </pre>
      ) : (
        <p className="ap-none">It answered with nothing in it.</p>
      )}
      {answer.truncated && <p className="ap-none">Only the first 256 KB.</p>}
      <Printed desk={desk} files={files} since={at} />
    </div>
  );
}

/** What it printed since the request went out: on the way it can be somebody else's request as well. */
function Printed({ desk, files, since }: { desk: Desk; files: readonly FunctionFile[]; since: number }) {
  const { app, visit } = desk;
  const { lines } = useLines({ id: app.id, env: app.name, kind: "output", narrow: none });
  const mine = lines?.filter((l) => l.t >= since - 500 && l.stream !== "system").slice(-60);
  const [whole, show] = useState(false);
  if (!mine?.length) return null;
  // An error is one line of what's wrong and twenty of where it was found.
  const error = printedError(mine, files);
  const said = error && !whole ? mine.filter((l) => l.stream !== "stderr") : mine;
  return (
    <section>
      <h3>
        Printed since
        <button type="button" className="an-link" onClick={() => visit("logs")}>
          All logs
        </button>
      </h3>
      {error && <p className="fn-why">{sentence(error.why)}</p>}
      {error && (
        <button type="button" className="fn-more" aria-expanded={whole} onClick={() => show(!whole)}>
          <ChevronRight />
          All of it
        </button>
      )}
      <ol>
        {said.map((l, i) => (
          <li key={i} data-bad={l.level === "error" || l.stream === "stderr" || undefined}>
            {l.text}
          </li>
        ))}
      </ol>
    </section>
  );
}
