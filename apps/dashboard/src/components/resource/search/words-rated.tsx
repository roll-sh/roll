import { useState, type FormEvent } from "react";
import { Eye, FileUp, Plus, Search as Find, Trash2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { searchApi } from "@/lib/search-api";
import { MAX_QUERIES, type Judgment, type JudgmentList } from "@/lib/search-evaluate";
import { Beside } from "../beside";
import { Choice, Pick } from "../settings";
import { Button } from "../states";
import { dateAt } from "../trace";
import { shown, type Hit } from "./compare";
import { engine, madePath, pathOf, useRecorded, useSearch, why } from "./data";
import { madeFrom, RATES, ratedIn, withRated } from "./scored";
import { bestOf } from "./searches";
import { nameProblem } from "./words";
import { useSearched } from "./words-rule";

export const ratedPath = (cluster: string, name: string) => `${pathOf(cluster)}/judgments/${encodeURIComponent(name)}`;
const readRated = async (cluster: string, name: string) => (await engine<{ judgments: Judgment[] }>("GET", ratedPath(cluster, name))).judgments;
export const some = (n: number, one: string, many = `${one}s`) => `${formatCount(n)} ${n === 1 ? one : many}`;
export const heldIn = (l: JudgmentList) => `${some(l.queries ?? 0, "search", "searches")}, ${some(l.ratings ?? 0, "rating")}`;

const SAMPLE = "query,_id,rating\nraincoat,p-4001,3\nraincoat,p-4005,0\nwool scarf,p-4002,3";
type From = "clicks" | "hand" | "file";

/** Searches with what they should find: rated here, taken from what people clicked, or brought along. */
export function NewRated({ taken, keeps, close, made }: { taken: readonly string[]; /** The indexes that keep what people search for, and so what they click. */ keeps: readonly string[]; close: () => void; made: (name: string) => void }) {
  const { cluster: c } = useSearch();
  const { first } = useSearched();
  const [from, choose] = useState<From>("hand");
  const [name, call] = useState<string>();
  const [index, pick] = useState(keeps.includes(first) ? first : (keeps[0] ?? ""));
  const [least, ask] = useState("10");
  const [text, type] = useState("");
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const wish = first && !nameProblem(first, taken) ? first : [2, 3, 4, 5, 6, 7, 8, 9].map((n) => `rated-${n}`).find((n) => !taken.includes(n)) ?? "";
  const is = name ?? wish;
  const make = async (put: () => Promise<unknown>) => {
    const problem = nameProblem(is, taken);
    if (problem) return say(problem);
    work(true);
    say("");
    try {
      await put();
      made(is);
    } catch (e) {
      say(why(e));
      work(false);
    }
  };
  const send = (e: FormEvent) => {
    e.preventDefault();
    if (busy) return;
    if (from === "file") return void make(async () => searchApi.putJudgmentList(c.id, is, ratedIn(text), "import"));
    void make(() => searchApi.judgmentsFromClicks(c.id, is, { index, min_searches: Math.max(5, Math.round(+least) || 10) }));
  };
  const open = async (f: File | undefined) => {
    if (!f) return;
    if (f.size > 20e6) return say("That's too large for a list of ratings.");
    type(await f.text());
    say("");
  };
  return (
    <Beside title="New ratings" close={close}>
      <div className="se-apps se-model se-rated">
        <Choice
          label="Where the ratings come from"
          value={from}
          options={[
            ["hand", "By hand"],
            ["clicks", "From clicks"],
            ["file", "From a file"],
          ]}
          onChange={(f) => (choose(f), say(""))}
        />
        <label>
          Name
          <input className="ls-text" autoComplete="off" autoCapitalize="none" spellCheck={false} value={is} onChange={(e) => (call(e.target.value), say(""))} />
        </label>
        {from === "hand" ? (
          <RateOne save={(query, ratings) => make(() => searchApi.putJudgmentList(c.id, is, withRated([], query, ratings)))} busy={busy} />
        ) : (
          <form className="se-apps se-model" onSubmit={send}>
            {from === "clicks" ? (
              keeps.length ? (
                <>
                  <p>What people clicked more than its place explains counts as right. What nobody clicked counts as wrong.</p>
                  <div className="se-set">
                    <span>Clicks in</span>
                    <Pick label="Clicks in" value={index} options={keeps.map((n) => [n, n] as const)} onChange={pick} />
                  </div>
                  <label className="se-set">
                    <span>Searched at least this often in 30 days</span>
                    <input className="ls-text" type="number" min={5} step={1} value={least} onChange={(e) => ask(e.target.value)} onBlur={() => ask(String(Math.max(5, Math.round(+least) || 10)))} />
                  </label>
                  <p>The list goes after 30 days, or as soon as the index stops keeping searches. You can keep it for good once it&apos;s made.</p>
                </>
              ) : (
                <p>This needs an index that keeps what people search for, which is turned on where the index is.</p>
              )
            ) : (
              <>
                <label>
                  A line for each rated document
                  <textarea
                    className="ls-text"
                    rows={9}
                    spellCheck={false}
                    value={text}
                    placeholder={SAMPLE}
                    onChange={(e) => (type(e.target.value), say(""))}
                    onDragOver={(e) => e.preventDefault()}
                    onDrop={(e) => {
                      e.preventDefault();
                      void open(e.dataTransfer.files[0]);
                    }}
                  />
                  <small>A table with query, _id and rating, or JSON. 3 is right, 1 is fine, 0 is wrong.</small>
                </label>
                <label className="rp-button se-filed">
                  <FileUp />
                  Open a file
                  <input type="file" accept=".csv,.json,text/csv,application/json" onChange={(e) => (void open(e.target.files?.[0]), (e.target.value = ""))} />
                </label>
              </>
            )}
            {(from === "file" || keeps.length > 0) && (
              <div>
                <Button type="submit" data-main disabled={busy || !is || (from === "file" && !text.trim())}>
                  {busy ? "Making it" : "Make it"}
                </Button>
              </div>
            )}
          </form>
        )}
        {wrong && <p role="alert">{wrong}</p>}
      </div>
    </Beside>
  );
}

/** One list: how it was made, its searches when somebody asks for them, and one more. */
export function Rated({ list, close, changed, gone }: { list: JudgmentList; close: () => void; changed: () => Promise<unknown>; gone: () => void }) {
  const recorded = useRecorded();
  const { cluster: c, can } = useSearch();
  const [all, set] = useState<Judgment[]>();
  const [adding, add] = useState(false);
  const [busy, work] = useState("");
  const [wrong, say] = useState("");
  const { says, until } = madeFrom(list);
  const run = async (what: string, act: () => Promise<unknown>) => {
    work(what);
    say("");
    try {
      await act();
    } catch (e) {
      say(why(e));
    }
    work("");
  };
  /** Written as a whole, so it's read again first: somebody else may have rated one meanwhile. */
  const put = async (change: (all: Judgment[]) => Judgment[]) => {
    const next = change(await readRated(c.id, list.name));
    if (next.length > MAX_QUERIES) throw new Error(`A list holds ${MAX_QUERIES} searches, and this one is full.`);
    await searchApi.putJudgmentList(c.id, list.name, next);
    set((was) => was && next);
    await changed();
  };
  const remove = () =>
    run("delete", async () => {
      if (!(await confirmAction(`Delete the ratings ${list.name}? Its ${heldIn(list)}, go with it, and that can't be undone.`, { action: "Delete", danger: true }))) return;
      await searchApi.deleteJudgmentList(c.id, list.name);
      gone();
    });
  return (
    <Beside title={list.name} close={close}>
      <div className="se-apps se-model se-rated">
        <p>{`${says}. ${heldIn(list)}.`}</p>
        {until && (
          <>
            <p>{`It goes on ${dateAt(until / 1000)}, or as soon as ${list.clicks?.index ?? "the index"} stops keeping searches.`}</p>
            {can.change && (
              <div>
                <Button disabled={!!busy} onClick={() => void run("keep", () => put((now) => now))}>
                  {busy === "keep" ? "Keeping it" : "Keep it for good"}
                </Button>
              </div>
            )}
          </>
        )}
        {adding ? (
          <RateOne save={(query, ratings) => run("add", async () => (await put((now) => withRated(now, query, ratings)), add(false)))} busy={busy === "add"} />
        ) : (
          <div>
            {!all && (
              <Button disabled={!!busy} title={recorded} onClick={() => void run("open", async () => set(await readRated(c.id, list.name)))}>
                <Eye />
                {busy === "open" ? "Reading" : "Show its searches"}
              </Button>
            )}
            {can.change && (
              <Button disabled={!!busy} onClick={() => add(true)}>
                <Plus />
                Rate one more
              </Button>
            )}
          </div>
        )}
        {wrong && <p role="alert">{wrong}</p>}
        {all && (
          <section>
            <ul className="se-rated-all">
              {all.slice(0, 200).map((j) => (
                <li key={j.query}>
                  <span title={j.query}>{j.query}</span>
                  <small>{`${formatCount(j.ratings.filter((r) => r.rating > 0).length)} right, ${formatCount(j.ratings.filter((r) => r.rating <= 0).length)} wrong`}</small>
                </li>
              ))}
            </ul>
            {all.length > 200 && <p>{`The first 200 of ${formatCount(all.length)}.`}</p>}
            {recorded && <p>{recorded}</p>}
          </section>
        )}
        {can.manage && (
          <footer>
            <Button disabled={!!busy} onClick={() => void remove()}>
              <Trash2 />
              Delete
            </Button>
          </footer>
        )}
      </div>
    </Beside>
  );
}

/** Types a search, and says of what it finds whether that's right. */
function RateOne({ save, busy }: { save: (query: string, ratings: { _id: string; rating: number }[]) => Promise<unknown>; busy: boolean }) {
  const recorded = useRecorded();
  const { cluster: c } = useSearch();
  const { names, first } = useSearched();
  const [index, choose] = useState("");
  const [text, type] = useState("");
  const [asking, ask] = useState(false);
  const [wrong, say] = useState("");
  const [found, set] = useState<{ of: string; hits: Hit[] }>();
  const [rated, rate] = useState<Record<string, string>>({});
  const at = index || first;
  const look = async (e: FormEvent) => {
    e.preventDefault();
    if (asking || !at || !text.trim()) return;
    ask(true);
    say("");
    try {
      const r = await engine<{ hits: { hits: Hit[] } }>("POST", `${madePath(c.id, at)}/search`, bestOf(text, 10));
      set({ of: text.trim(), hits: r.hits.hits });
      rate({});
    } catch (e) {
      say(why(e));
    }
    ask(false);
  };
  const many = Object.keys(rated).length;
  return (
    <section className="se-rating">
      <form onSubmit={look}>
        <label className="se-words-find">
          <Find />
          <input aria-label="A search people type" placeholder="A search people type" value={text} onChange={(e) => type(e.target.value)} />
        </label>
        <Button type="submit" disabled={asking || !text.trim() || !at}>
          {asking ? "Looking" : "Search"}
        </Button>
      </form>
      {names.length > 1 && (
        <p>
          In <Pick plain label="Index" value={at} options={names.map((n) => [n, n] as const)} onChange={(n) => (choose(n), set(undefined))} />
        </p>
      )}
      {wrong && <p role="alert">{wrong}</p>}
      {found && (
        <>
          <p role="status">{found.hits.length ? `Should somebody who types "${found.of}" find these? What you leave out counts as not rated.` : "Nothing was found, so there's nothing to rate."}</p>
          <ol>
            {found.hits.map((h) => (
              <li key={h._id}>
                <span>
                  {shown(h, []).title?.replace(/<\/?em>/g, "") ?? h._id}
                  <small>{h._id}</small>
                </span>
                <Choice label={`Is ${h._id} right`} value={rated[h._id] ?? ""} options={RATES} onChange={(v) => rate((all) => ({ ...all, [h._id]: v }))} />
              </li>
            ))}
          </ol>
          {found.hits.length > 0 && (
            <div>
              <Button data-main disabled={busy || !many} onClick={() => void save(found.of, Object.entries(rated).map(([_id, r]) => ({ _id, rating: +r })))}>
                {busy ? "Saving" : many ? `Keep ${some(many, "rating")}` : "Keep the ratings"}
              </Button>
            </div>
          )}
          {recorded && <p>{recorded}</p>}
        </>
      )}
    </section>
  );
}
