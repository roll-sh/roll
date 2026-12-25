import { useMemo, useState } from "react";
import { ArrowRight, ChevronRight, Plus, X } from "lucide-react";
import { putDraft, useDraft } from "@/lib/drafts";
import { formatCount } from "@/lib/format-count";
import { searchApi } from "@/lib/search-api";
import type { Evaluation, JudgmentList } from "@/lib/search-evaluate";
import { defaultConfig, type Config, type Offer, type SemanticTarget } from "@/lib/search-playground";
import { usePageAddress } from "../address";
import { CopyButton } from "../copy";
import { AskAdmins } from "../people";
import { Folded, Pick } from "../settings";
import { Button, Heard, Say } from "../states";
import { dateAt } from "../trace";
import { engine, indexesPath, markOf, useRecorded, useSearch, why } from "./data";
import { useOnce } from "./once";
import { byOf, configurationOf, madeFrom, METRICS, outcome, scoreOf, type Metric } from "./scored";
import { useOffer, Way, WayBelow, WAYS } from "./way";
import { Which } from "./which";
import { readsOf, type FlatSettings } from "./words";
import { heldIn, NewRated, Rated, some } from "./words-rated";
import { useSearched } from "./words-rule";
import "./score.css";

type Kept = { list?: string; index?: string; metric: Metric };
type Sides = { both: boolean; sides?: [Config, Config] };

/** How good a way of searching is, from searches somebody rated: one by itself, or a change against what's there now. */
export function Score() {
  const { cluster: c, can } = useSearch();
  if (!can.contents)
    return (
      <Say title="A score opens what's stored">
        It searches with real words and reads what they find. <AskAdmins environment={markOf(c)} />
      </Say>
    );
  return <Scoring key={c.id} />;
}

function Scoring() {
  const { cluster: c, can } = useSearch();
  const { first } = useSearched();
  const read = async () => (await searchApi.judgmentLists(c.id)).lists;
  const [lists, set, waiting] = useOnce<JudgmentList[]>(`${c.id} rated`, read);
  const [keeps] = useOnce(`${c.id} keeps`, () => engine<FlatSettings>("GET", `${indexesPath(c.id)}/*/settings?flat_settings=true`).then((s) => readsOf(s).filter((r) => r.keeps).map((r) => r.index), () => []));
  const [kept, keep] = useDraft<Kept>(`score:${c.id}`, () => ({ metric: "ndcg" }));
  /** What's open beside it: a new list, or one by its name. */
  const [open, show] = useState<{ name?: string }>();
  if (!lists) return <div className="se-words-wait">{waiting}</div>;
  const alive = lists.filter((l) => !l.expired);
  const list = alive.find((l) => l.name === kept.list) ?? alive[0];
  const index = kept.index || list?.clicks?.index || first;
  const one = open?.name && lists.find((l) => l.name === open.name);
  return (
    <div className="ns-rowsof">
      <div className="se-models se-words se-score">
        <div>
          <section>
            <header>
              <div>
                <h2>What people should find</h2>
                <p>Say of a few searches which documents are right. Every way of searching then gets a score out of 100, before anybody else sees it.</p>
              </div>
              {can.change && (
                <Button aria-expanded={!!open && !open.name} onClick={() => show({})}>
                  <Plus />
                  New ratings
                </Button>
              )}
            </header>
            {lists.length ? (
              <ul>
                {lists.map((l) => {
                  const { says, until } = madeFrom(l);
                  const gone = !alive.includes(l);
                  return (
                    <li key={l.name}>
                      <button aria-expanded={open?.name === l.name} onClick={() => show({ name: l.name })}>
                        <span>
                          <strong>{l.name}</strong>
                        </span>
                        <span>{heldIn(l)}</span>
                        <span>{gone ? "Its 30 days are over" : until ? `${says}, until ${dateAt(until / 1000)}` : says}</span>
                        <ChevronRight />
                      </button>
                    </li>
                  );
                })}
              </ul>
            ) : (
              <p data-none="">{can.change ? "Nothing is rated yet. Ten searches people really type are a good start." : "Nothing is rated yet. A developer or an admin can start."}</p>
            )}
          </section>
          {list && index && <Ways key={index} index={index} list={list} lists={alive} metric={kept.metric} change={(k) => keep((was) => ({ ...was, ...k }))} />}
        </div>
      </div>
      {open && !open.name && <NewRated taken={lists.map((l) => l.name)} keeps={keeps ?? []} close={() => show(undefined)} made={async (name) => (set(await read().catch(() => lists)), keep((k) => ({ ...k, list: name })), show({ name }))} />}
      {one && <Rated key={one.name} list={one} close={() => show(undefined)} changed={async () => set(await read())} gone={() => (set(lists.filter((l) => l !== one)), show(undefined))} />}
    </div>
  );
}

function Ways({ index, list, lists, metric, change }: { index: string; list: JudgmentList; lists: readonly JudgmentList[]; metric: Metric; change: (k: Partial<Kept>) => void }) {
  const has = useOffer(index);
  return (
    <section>
      <header>
        <div>
          <h2>How it searches</h2>
          <div className="se-score-of">
            <span>In</span>
            <Which one view={index} visit={(i) => change({ index: i })} />
            {lists.length > 1 && (
              <>
                <span>with the ratings</span>
                <Pick plain label="Ratings" value={list.name} options={lists.map((l) => [l.name, l.name] as const)} onChange={(name) => change({ list: name })} />
              </>
            )}
          </div>
        </div>
      </header>
      <Heard of={{ ...has.made, value: has.models && has.offer }} what="its fields">
        {(offer) => <Tried index={index} offer={offer} meanings={has.meanings} list={list} metric={metric} change={change} />}
      </Heard>
    </section>
  );
}

function Tried({ index, offer, meanings, list, metric, change }: { index: string; offer: Offer; meanings: SemanticTarget[]; list: JudgmentList; metric: Metric; change: (k: Partial<Kept>) => void }) {
  const { cluster: c } = useSearch();
  const { go } = usePageAddress();
  const [d, keep] = useDraft<Sides>(`score:${c.id}:${index}`, () => ({ both: false }));
  const sides = useMemo(() => d.sides ?? ([defaultConfig("keyword", offer, meanings), defaultConfig(meanings.length ? "hybrid" : "keyword", offer, meanings)] as [Config, Config]), [d.sides, offer, meanings]);
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  /** With what it was scored: another choice since then makes the score an old one. */
  const [said, set] = useState<{ of: string; is: Evaluation }>();
  const of = JSON.stringify([list.name, list.built_at, metric, d.both, d.both ? sides : sides[0]]);
  const put = (i: number, cfg: Config) => (say(""), keep((k) => ({ ...k, sides: i ? [sides[0], cfg] : [cfg, sides[1]] })));
  const names = ["now", "change"];
  const configurations = () => (d.both ? sides : [sides[0]]).map((cfg, i) => configurationOf(names[i], cfg, index));
  const run = async () => {
    if (busy) return;
    say("");
    try {
      const body = { judgments_list: list.name, configurations: configurations(), metric: METRICS[metric].metric };
      work(true);
      set({ of, is: await searchApi.evaluate(c.id, index, body) });
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  /** Both ways beside each other, with this search typed in. */
  const look = (query: string) => {
    putDraft(`compare:${c.id}:${index}`, { query, size: 10, both: d.both, sides });
    go({ place: "tools", item: "compare", index });
  };
  return (
    <>
      <div className="se-score-ways" data-both={d.both || undefined}>
        {(d.both ? [0, 1] : [0]).map((i) => (
          <div key={i} role="group" aria-label={i ? "The change" : "Now"}>
            <div>
              <strong>{d.both ? (i ? "The change" : "Now") : "This way"}</strong>
              <Way cfg={sides[i]} change={(cfg) => put(i, cfg)} index={index} offer={offer} meanings={meanings} query="" size={10} name={WAYS[sides[i].mode]} usual={defaultConfig(sides[i].mode, offer, meanings)} />
              {i === 1 && (
                <button className="ls-remove" aria-label="Without the change" title="Without the change" onClick={() => keep((k) => ({ ...k, both: false }))}>
                  <X />
                </button>
              )}
            </div>
            <WayBelow cfg={sides[i]} change={(cfg) => put(i, cfg)} index={index} offer={offer} meanings={meanings} send={() => void run()} />
          </div>
        ))}
      </div>
      <div className="se-score-go">
        <Button data-main disabled={busy} onClick={() => void run()}>
          {busy ? "Searching" : d.both ? "Compare them" : "Score it"}
        </Button>
        {!d.both && (
          <Button onClick={() => keep((k) => ({ ...k, both: true, sides }))}>
            <Plus />A change to compare
          </Button>
        )}
        <Pick plain label="What counts" value={metric} options={(Object.keys(METRICS) as Metric[]).map((m) => [m, METRICS[m].says] as const)} onChange={(m) => change({ metric: m })} />
        <small>{METRICS[metric].more}</small>
      </div>
      {wrong && <p role="alert">{wrong}</p>}
      {said && <Said is={said.is} old={said.of !== of} asking={busy} look={look} />}
      <Folded title="The same before each release">
        <Before index={index} list={list.name} both={d.both} files={configurations} />
      </Folded>
    </>
  );
}

/** Drawn at once, the ones that need it most first. */
const DRAWN = 25;

function Said({ is, old, asking, look }: { is: Evaluation; old: boolean; asking: boolean; look: (query: string) => void }) {
  const recorded = useRecorded();
  const c = is.comparison;
  const failed = is.configurations.flatMap((x) => x.queries.filter((q) => q.failure));
  const alone = useMemo(() => (c ? [] : is.configurations[0].queries.filter((q) => q.score !== null).sort((a, b) => a.score! - b.score!)), [c, is]);
  return (
    <div className="se-scored" data-asking={asking || old || undefined} aria-live="polite">
      <div>
        {is.configurations.map((x, i) => (
          <div key={x.name}>
            <span>{c ? (i ? "The change" : "Now") : "Score"}</span>
            <strong>{scoreOf(x.score)}</strong>
          </div>
        ))}
        <p>
          {c ? outcome(c) : `Out of 100, over ${some(is.queries, "rated search", "rated searches")}.`}
          {c && <small>{`${formatCount(c.better)} better, ${formatCount(c.worse)} worse, ${formatCount(c.unchanged)} the same`}</small>}
          {old && !asking && <small>You changed something since. Score it again.</small>}
        </p>
      </div>
      {failed.length > 0 && <p role="alert">{`${some(failed.length, "search", "searches")} failed: ${failed[0].failure}`}</p>}
      {c ? (
        <>
          <Moved title="Worse with the change" all={c.worse_queries} many={c.worse} look={look} />
          <Moved title="Better with the change" all={c.better_queries} many={c.better} look={look} />
        </>
      ) : (
        alone.length > 0 && (
          <section>
            <h3>Lowest first</h3>
            <ul>
              {alone.slice(0, DRAWN).map((q) => (
                <li key={q.query}>
                  <button title="See what it finds" onClick={() => look(q.query)}>
                    <span>{q.query}</span>
                    <small>{q.unrated ? `${q.unrated} it finds ${q.unrated === 1 ? "isn't" : "aren't"} rated` : ""}</small>
                    <span>{scoreOf(q.score)}</span>
                    <ChevronRight />
                  </button>
                </li>
              ))}
            </ul>
            {alone.length > DRAWN && <p data-none="">{`${formatCount(alone.length - DRAWN)} more score at least ${scoreOf(alone[DRAWN].score)}.`}</p>}
          </section>
        )
      )}
      {recorded && <p data-none="">{recorded}</p>}
    </div>
  );
}

function Moved({ title, all, many, look }: { title: string; all: { query: string; baseline: number; candidate: number; difference: number }[]; many: number; look: (query: string) => void }) {
  if (!all.length) return null;
  return (
    <section>
      <h3>{title}</h3>
      <ul>
        {all.slice(0, DRAWN).map((q) => (
          <li key={q.query}>
            <button title="See both ways beside each other" onClick={() => look(q.query)}>
              <span>{q.query}</span>
              <small>
                {scoreOf(q.baseline)}
                <ArrowRight aria-label="to" />
                {scoreOf(q.candidate)}
              </small>
              <span>{byOf(q.difference)}</span>
              <ChevronRight />
            </button>
          </li>
        ))}
      </ul>
      {many > Math.min(DRAWN, all.length) && <p data-none="">{`${formatCount(many - Math.min(DRAWN, all.length))} more moved less.`}</p>}
    </section>
  );
}

/** What a pipeline runs, so that a change which finds less never goes out. */
function Before({ index, list, both, files }: { index: string; list: string; both: boolean; files: () => { name: string }[] }) {
  const { cluster: c } = useSearch();
  const line = [`roll search index evaluate ${c.name} ${index}`, `--judgments-list ${list}`, "--config @now.json", both ? "--config @change.json --fail-on-worse" : "--fail-below 0.8"].join(" \\\n  ");
  let all: { name: string }[] = [];
  let wrong = "";
  try {
    all = files();
  } catch (e) {
    wrong = why(e);
  }
  return (
    <>
      <p>{both ? "It fails when the change finds less than what's there now." : "It fails when the score is under 80."} Keep each way as a file beside it.</p>
      <div className="ns-code">
        <pre tabIndex={0}>{line}</pre>
        <div>
          {all.map(({ name, ...way }) => (
            <CopyButton key={name} text={JSON.stringify(way, null, 2)} label={`${name}.json`} plain className="rp-place" />
          ))}
          <CopyButton text={line} plain className="rp-place" />
        </div>
      </div>
      {wrong && <p role="alert">{wrong}</p>}
    </>
  );
}
