import { useCallback, useEffect, useState } from "react";
import { SquareTerminal, Trash2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { esJson } from "@/lib/search-api";
import { historyQuery } from "@/lib/search-watcher";
import { inWords } from "../nosql/data";
import { Button } from "../states";
import { ChangeHere } from "./change-here";
import { intoView, moment, useSearch, why } from "./data";
import { Form } from "./watch-form";
import { foundSays, goingOn, lookOf, LOOKS, looksEvery, looksFor, looksWhen, muted, mutes, tellers, tells, typedOf, untold, watchSays, type Looked, type Row } from "./watches";

const FIRST = 20;

/** One watch: how it's doing, trying it, what it saw lately. */
export function OneWatch({ row: r, stopped, again, gone }: { row: Row; stopped: boolean; again: () => Promise<void>; gone: () => void }) {
  const { cluster: c, write, parentOf } = useSearch();
  const [busy, work] = useState("");
  const [wrong, say] = useState("");
  const [said, tell] = useState("");
  const [editing, edit] = useState<boolean>();
  const [looks, set] = useState<Looked[]>();
  const [unread, miss] = useState("");
  const [most, show] = useState(FIRST);
  const off = r.status.state?.active === false;
  const is = stopped && !off ? { says: "Stopped, as they all are" } : watchSays(r);
  const path = `/_watcher/watch/${encodeURIComponent(r._id)}`;
  const to = tellers(r.watch);
  const told = tells(r.watch);
  const typed = typedOf(r);
  const reaches = to.join();
  const read = useCallback(
    async (size: number) => {
      miss("");
      try {
        const { hits } = await esJson<{ hits: { hits: { _id: string; _source: object }[] } }>(c.id, "POST", "/.watcher-history-*/_search?expand_wildcards=all&ignore_unavailable=true", { ...historyQuery(r._id, size + 1), _source: LOOKS });
        set(hits.hits.map((h) => lookOf(h._id, h._source, reaches.split(","))));
      } catch (e) {
        miss(why(e));
      }
    },
    [c.id, r._id, reaches],
  );
  useEffect(() => void read(most), [read, most]);
  const run = async (what: string, act: () => Promise<unknown>) => {
    work(what);
    say("");
    tell("");
    try {
      await act();
    } catch (e) {
      say(why(e));
    }
    work("");
  };
  const attempt = () =>
    run("try", async () => {
      const { watch_record } = await esJson<{ watch_record: object }>(c.id, "POST", `${path}/_execute`, { action_modes: { _all: "force_simulate" } });
      const l = lookOf("", watch_record, to);
      if (l.bad) return say(l.says);
      const n = l.found === undefined ? "Looked" : l.found ? `${l.found.toLocaleString("en")} found` : "None found";
      tell(`${n} just now, so ${l.met ? (told.length ? `it would tell ${told.join(", ")}` : "it would say so here") : "it would stay quiet"}. Nothing was sent.`);
    });
  const send = () =>
    run("send", async () => {
      const { watch_record } = await esJson<{ watch_record: { state?: string } }>(c.id, "POST", `${path}/_execute`, { ignore_condition: true, action_modes: { _all: "skip", ...Object.fromEntries(to.map((id) => [id, "force_execute"])) } });
      const l = lookOf("", watch_record, to);
      if (l.bad) say(l.says);
      else tell(l.told ? `Sent to ${told.join(", ")}.` : "Nothing was sent: its own conditions kept it back.");
    });
  const remove = async () => {
    if (!(await confirmAction(`Delete ${r._id}? It stops looking, and nobody is told any more.`, { action: "Delete", danger: true }))) return;
    await run("delete", async () => {
      await esJson(c.id, "DELETE", path);
      gone();
      await again();
    });
  };
  const every = looksEvery(r.watch);
  const next = every && r.status.last_checked && !off && !stopped ? (Date.parse(r.status.last_checked) - Date.now()) / 1000 + every : 0;
  const no = looks || unread ? untold(r.status, looks?.[0]) : undefined;
  return (
    <div className="se-feed">
      <div>
        <header>
          <div>
            <h2>{r._id}</h2>
            <p role="status" data-bad={"bad" in is ? is.bad : undefined}>
              {/* A change begins its counting anew. */}
              {!r.status.last_checked && !off && !stopped && looks?.length ? "Hasn't looked since it was changed" : is.says}
              {next > 60 && `, looks again in ${inWords(next, 1)}`}
            </p>
          </div>
          <div>
            {mutes(r) && !stopped && (
              <Button disabled={!!busy} onClick={() => void run("mute", async () => (await esJson(c.id, "PUT", `${path}/_ack`), await again()))}>
                Mute until it&apos;s over
              </Button>
            )}
            <Button data-main={off || undefined} disabled={!!busy} onClick={() => void run("pause", async () => (await esJson(c.id, "PUT", `${path}/${off ? "_activate" : "_deactivate"}`), await again()))}>
              {off ? "Go on" : "Pause"}
            </Button>
          </div>
        </header>
        {goingOn(r.status) && muted(r) && <p>It tells you again the next time this starts.</p>}
        {!off && no && <p role="alert">{no}</p>}
        {off && to.length > 0 && parentOf(c) && <p>If it came with the branch, it has lost its address, so nobody is told twice. Give it one of its own before it goes on.</p>}
        {wrong && (
          <p role="alert" ref={intoView}>
            {wrong}
          </p>
        )}
        {said && <p role="status">{said}</p>}
        {editing && typed ? (
          <ChangeHere close={() => edit(false)}>
            <Form
              kind={typed.kind}
              was={typed}
              held={r}
              others={[]}
              done={async () => {
                await again();
                edit(false);
              }}
              close={() => edit(false)}
            />
          </ChangeHere>
        ) : (
          <dl>
            <div>
              <dt>Waits for</dt>
              <dd>{looksFor(r)}</dd>
            </div>
            <div>
              <dt>Looks</dt>
              <dd>{looksWhen(r.watch)}</dd>
            </div>
            <div>
              <dt>Tells</dt>
              <dd>{told.length ? told.join(", ") : "Nobody. It only shows here"}</dd>
            </div>
            {typed && told.length > 0 && (
              <div>
                <dt>While it goes on</dt>
                <dd>{typed.again === "1h" ? "Once an hour" : typed.again === "1d" ? "Once a day" : typed.again ? `Once in ${typed.again}` : "Every time it looks"}</dd>
              </div>
            )}
          </dl>
        )}
        {!editing && (
          <div className="se-does">
            <Button disabled={!!busy} onClick={() => void attempt()}>
              {busy === "try" ? "Looking" : "Try it now"}
            </Button>
            {to.length > 0 && (
              <Button disabled={!!busy} onClick={() => void send()}>
                {busy === "send" ? "Sending" : "Send a test"}
              </Button>
            )}
          </div>
        )}
        <section className="se-looks">
          <h3>What it saw</h3>
          {unread ? (
            <p role="alert">{unread}</p>
          ) : looks?.length ? (
            <ul>
              {looks.slice(0, most).map((l) => (
                <li key={l.id}>
                  <span>{l.at ? moment(l.at / 1000) : ""}</span>
                  <span data-bad={l.bad}>{l.says}</span>
                  <small>{foundSays(l.found)}</small>
                </li>
              ))}
            </ul>
          ) : (
            looks && <p>It hasn&apos;t looked yet.</p>
          )}
          {looks && looks.length > most && (
            <button className="ns-follow" onClick={() => show(most * 5)}>
              Show more
            </button>
          )}
        </section>
        <footer>
          {typed && !editing && (
            <Button
              autoFocus={editing === false}
              onClick={() => {
                edit(true);
                say("");
                tell("");
              }}
            >
              Change it
            </Button>
          )}
          <Button
            onClick={() => {
              const { _seq_no: seq } = r as Row & { _seq_no?: number };
              const more = [seq !== undefined && `if_seq_no=${seq}&if_primary_term=1`, off && "active=false"].filter(Boolean).join("&");
              write(`PUT ${path}${more && `?${more}`}\n${JSON.stringify(r.watch, null, 2)}`);
            }}
          >
            <SquareTerminal />
            {typed ? "Open in Console" : "Change it in Console"}
          </Button>
          <Button disabled={!!busy} onClick={() => void remove()}>
            <Trash2 />
            Delete
          </Button>
        </footer>
      </div>
    </div>
  );
}
