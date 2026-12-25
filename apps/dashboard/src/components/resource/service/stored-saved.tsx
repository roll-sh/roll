import { useEffect, useId, useMemo, useRef, useState, type FormEvent, type KeyboardEvent, type ReactNode } from "react";
import { Check, Copy, Search } from "lucide-react";
import { appsApi, type QueryLink, type QueryVersion, type SavedQuery } from "@/lib/apps-api";
import { formatCount } from "@/lib/format-count";
import { noticeFailed } from "@/lib/notice";
import { confirmAction } from "@/components/confirm-dialog";
import { Beside } from "../beside";
import { Pick } from "../settings";
import { Button, Failed, Wait } from "../states";
import { useCopied } from "../top-row";
import { calledBy } from "./data";
import type { Desk } from "./desk";
import { AGES, DAYS, inARow } from "./stored";
import { ago, refusalOf, span, until, whole } from "./words";
import { useShownOnce } from "../here";

/** The queries somebody saved here, to open one. */
export function SavedPick({ all, value, pick }: { all: readonly SavedQuery[]; value?: SavedQuery; pick: (q: SavedQuery) => void }) {
  const [term, find] = useState("");
  const [cursor, move] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  const found = useMemo(() => {
    const asked = term.trim().toLowerCase();
    return asked ? all.filter((q) => (q.name + " " + q.query).toLowerCase().includes(asked)) : all;
  }, [all, term]);
  const keys = (e: KeyboardEvent) => {
    const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (by) move((i) => Math.max(0, Math.min(found.length - 1, i + by)));
    else if (e.key === "Enter" && found[cursor]) pick(found[cursor]);
    else return;
    e.preventDefault();
  };
  useEffect(() => {
    list.current?.children[cursor]?.scrollIntoView({ block: "nearest" });
  }, [cursor]);
  return (
    <div onKeyDown={keys}>
      {all.length > 6 && (
        <label>
          <Search />
          <input
            autoFocus
            aria-label="Find a query"
            placeholder="Find a query"
            value={term}
            onChange={(e) => {
              find(e.target.value);
              move(0);
            }}
          />
        </label>
      )}
      <div ref={list} role="listbox" aria-label="Saved queries" tabIndex={all.length > 6 ? undefined : 0}>
        {found.map((q, i) => (
          <button type="button" key={q.id} role="option" aria-selected={q === value} data-cursor={i === cursor} onPointerMove={() => i !== cursor && move(i)} onClick={() => pick(q)}>
            <span>{q.name}</span>
            {q === value && <Check />}
          </button>
        ))}
      </div>
      {!found.length && <p>No query has that name</p>}
    </div>
  );
}

/** What a query is called, for one that's new and for one that's called something else now. */
export function NameIt({ was = "", verb, save }: { was?: string; verb: string; save: (name: string) => Promise<unknown> }) {
  const [name, type] = useState(was);
  const [wrong, say] = useState("");
  const [busy, set] = useState(false);
  const id = useId();
  const send = async (e: FormEvent) => {
    e.preventDefault();
    set(true);
    say("");
    try {
      await save(name.trim());
    } catch (x) {
      say(refusalOf(x));
      set(false);
    }
  };
  return (
    <form className="sd-name" onSubmit={(e) => void send(e)}>
      <input autoFocus aria-label="Its name" placeholder="Orders this week" maxLength={100} spellCheck={false} autoComplete="off" value={name} aria-invalid={!!wrong || undefined} aria-describedby={wrong ? id : undefined} onFocus={(e) => e.target.select()} onChange={(e) => type(e.target.value)} />
      <Button type="submit" data-main="" disabled={busy || !name.trim() || name.trim() === was}>
        {verb}
      </Button>
      {wrong && (
        <em id={id} role="alert">
          {wrong}
        </em>
      )}
    </form>
  );
}

/** What it said before it was changed, for whoever wants one of them back. */
export function Earlier({ desk, query, close, use }: { desk: Desk; query: SavedQuery; close: () => void; use: (text: string) => void }) {
  const { app, who } = desk;
  const nameOf = (by: string | null) => (by ? (who(by).me ? "You" : who(by).name) : "");
  const [all, set] = useState<readonly QueryVersion[]>();
  const [error, fail] = useState<Error>();
  const [open, show] = useState<string>();
  const [texts, put] = useState<Readonly<Record<string, string>>>({});
  const read = () => appsApi.queryVersions(app.id, app.name, query.id).then(set, fail);
  useEffect(() => {
    void read();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once for each version it gets
  }, [query.id, query.version]);
  const look = (v: QueryVersion) => {
    show(open === v.id ? undefined : v.id);
    if (texts[v.id] === undefined) appsApi.queryVersion(app.id, app.name, query.id, v.id).then((x) => put((was) => ({ ...was, [v.id]: x.query ?? "" })), (e: unknown) => noticeFailed("Couldn't read it", e));
  };
  return (
    <Beside title={`${query.name}, before`} close={close}>
      {error && !all ? (
        <Failed what="its earlier texts" error={error} again={read} />
      ) : !all ? (
        <Wait />
      ) : !all.length ? (
        <p className="ap-none">It hasn&apos;t been changed since it was saved.</p>
      ) : (
        <ul className="sd-before">
          {all.map((v) => (
            <li key={v.id}>
              <button type="button" aria-expanded={open === v.id} onClick={() => look(v)}>
                <strong>{nameOf(v.created_by) || "Somebody"}</strong>
                <time title={whole(v.created_at)}>{ago(v.created_at)}</time>
              </button>
              {open === v.id && texts[v.id] !== undefined && (
                <div>
                  <pre>{texts[v.id]}</pre>
                  <Button onClick={() => use(texts[v.id])}>Use this text</Button>
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </Beside>
  );
}

/** Why one reads for nobody, though nobody stopped it. It's asked on each read, so it isn't over until somebody takes it off. */
const stopped = (l: QueryLink, by: string) => `Shows nothing while ${by} can't ${l.stopped_reason === "database" ? "read this database" : "make links here"}. It works again if that changes.`;

type LinksProps = { desk: Desk; query: SavedQuery; links?: readonly QueryLink[]; heard: (links: readonly QueryLink[]) => void; close: () => void; /** What it gave when it last ran as it's saved. */ gives?: readonly string[]; /** Columns added later are in it too. */ all: boolean; /** Runs it as it's saved. */ run: ReactNode };
/** Links that show what a query finds to whoever has one. None is made before it's known what it gives away. */
export function Links({ desk, query, links, heard, close, gives, all, run }: LinksProps) {
  const { app, who } = desk;
  const [days, setDays] = useState(1);
  const [age, setAge] = useState(300);
  const [busy, set] = useState(false);
  const [made, setMade] = useShownOnce<{ id: string; url: string }>("the new link");
  const [error, fail] = useState<Error>();
  const read = () => appsApi.queryLinks(app.id, app.name, query.id).then(heard, fail);
  useEffect(() => {
    void read();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- as it opens
  }, [query.id]);
  const make = async () => {
    const sees = gives?.length ? inARow(gives) : "whatever it finds";
    if (!links?.some((l) => !l.stopped_at) && !(await confirmAction(`Make a public link? Anyone with it sees ${sees}, without signing in, for ${days === 1 ? "a day" : `${days} days`}.`, { action: "Make the link" }))) return;
    set(true);
    try {
      const { url, ...l } = await appsApi.addQueryLink(app.id, app.name, query.id, { days, max_age: age });
      setMade({ id: l.id, url }, { name: `The link to ${query.name}`, end: () => appsApi.deleteQueryLink(app.id, app.name, query.id, l.id) });
      heard([l, ...(links ?? [])]);
    } catch (e) {
      noticeFailed("Couldn't make a link", e);
    }
    set(false);
  };
  const stop = async (l: QueryLink) => {
    if (!l.stopped_at && !(await confirmAction(l.reads ? `Stop this link? It was read ${formatCount(l.reads)} ${l.reads === 1 ? "time" : "times"}, and whoever has it gets nothing from now on.` : "Stop this link? Whoever has it gets nothing from now on.", { action: "Stop it" }))) return;
    try {
      await appsApi.deleteQueryLink(app.id, app.name, query.id, l.id);
      heard((links ?? []).filter((x) => x.id !== l.id));
      if (made?.id === l.id) setMade(undefined);
    } catch (e) {
      noticeFailed("Couldn't stop it", e);
    }
  };
  return (
    <Beside title={`Links to ${query.name}`} close={close}>
      <div className="sd-links">
        {!gives ? (
          <>
            <p>Run it first, so you see what a link gives away.</p>
            {run}
          </>
        ) : (
          <>
            <p>
              {gives.length ? <>Anyone with a link sees <b>{inARow(gives)}</b>. No sign-in.</> : "It finds nothing now. Anyone with a link sees whatever it finds later. No sign-in."}
              {all && gives.length > 0 && " Columns added later show too."}
            </p>
            <dl>
              <dt>Works for</dt>
              <dd>
                <Pick label="How long it works" value={days} options={DAYS} onChange={setDays} />
              </dd>
              <dt>What it shows</dt>
              <dd>
                <Pick label="How old what it shows may be" value={age} options={AGES} onChange={setAge} />
              </dd>
            </dl>
            <Button data-main="" disabled={busy} onClick={() => void make()}>
              {busy ? "Making it" : "Make a link"}
            </Button>
          </>
        )}
        {made && <Url url={made.url} />}
        {error && !links ? (
          <Failed what="its links" error={error} again={read} />
        ) : !links ? (
          <Wait />
        ) : (
          links.length > 0 && (
            <ul>
              {links.map((l) => (
                <li key={l.id}>
                  <div>
                    <strong>{made?.id === l.id ? "The new one" : l.created_by && calledBy(who(l.created_by)) ? `By ${calledBy(who(l.created_by))}, ${ago(l.created_at)}` : `Made ${ago(l.created_at)}`}</strong>
                    {l.stopped_at ? (
                      <small data-bad="">{stopped(l, (l.created_by && calledBy(who(l.created_by))) || "whoever made it")}</small>
                    ) : (
                      <small>
                        {l.reads ? `Read ${formatCount(l.reads)} ${l.reads === 1 ? "time" : "times"}${l.last_read_at ? `, last ${ago(l.last_read_at)}` : ""}` : "Not read yet"}. <time title={whole(l.expires_at)}>Ends {until(l.expires_at)}</time>
                        {l.max_age > 0 && `. What it shows can be ${span(l.max_age * 1000)} old`}
                        {l.stale_from ? `. The last time it showed what was read ${ago(l.stale_from)}, as it couldn't be read again right then` : ""}
                      </small>
                    )}
                  </div>
                  <Button onClick={() => void stop(l)}>{l.stopped_at ? "Take it off" : "Stop"}</Button>
                </li>
              ))}
            </ul>
          )
        )}
      </div>
    </Beside>
  );
}
/** Shown the one time it's known. */
function Url({ url }: { url: string }) {
  const [copied, copy] = useCopied();
  return (
    <div className="sd-url" role="status">
      <button type="button" title="Copy" aria-label={copied ? "Copied" : "Copy the link"} onClick={() => copy(url)}>
        <code>{url}</code>
        {copied ? <Check /> : <Copy />}
      </button>
      <small>
        It&apos;s shown this once. With <code>?format=csv</code> at its end it&apos;s a file.
      </small>
    </div>
  );
}

export const Rows = ({ title, end, children }: { title: string; end?: ReactNode; children: ReactNode }) => (
  <section>
    <h3>
      {title}
      {end}
    </h3>
    {children}
  </section>
);
