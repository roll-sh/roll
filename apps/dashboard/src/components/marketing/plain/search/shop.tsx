import { useEffect, useMemo, useRef, useState } from "react";
import { Search, X } from "lucide-react";
import { still } from "../../building/ticker";
import { LiveBot } from "../../building/live-bot";
import { BOTS, type Bot } from "../../bots";
import { WRAP } from "../../layout";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { because, search } from "./engine";
import { everything, ranked, Things } from "./shelf";
import { thing, THINGS, type ThingId } from "./things";

const SHOPPERS: readonly { bot: Bot; types: string }[] = [
  { bot: BOTS.rex, types: "yelow lmap" },
  { bot: BOTS.juno, types: "cofee" },
  { bot: BOTS.otto, types: "umbrela" },
  { bot: BOTS.zed, types: "to sit on" },
];
const COUNT = ["Nothing", "One thing", "Two things", "Three things", "Four things", "Five things", "Six things", "Seven things"];

/** A search box as big as a search box gets, over a shop: whatever is typed in it, the best match walks to the front. */
export function Shop({ taught }: { taught: Readonly<Record<string, string>> }) {
  const scene = useRef<HTMLDivElement>(null);
  const [query, setQuery] = useState("");
  const byItself = useRef(true);
  const script = useScript();

  const type = async (text: string, wait: (ms: number) => Promise<void>) => {
    for (let i = 1; i <= text.length; i++) {
      setQuery(text.slice(0, i));
      await wait(95);
    }
  };
  useByItself(scene, 900, () => {
    script.start(async (wait) => {
      await type(SHOPPERS[0].types, wait);
      await wait(3600);
      await type(SHOPPERS[1].types, wait);
    });
  }, () => {
    script.stop();
  }, 0.4);
  useEffect(() => {
    if (still()) setQuery(SHOPPERS[0].types);
  }, []);

  const found = useMemo(() => search<ThingId>(THINGS, query, taught), [query, taught]);
  const empty = !query.trim();
  const places = useMemo(() => (empty ? everything() : ranked(found.hits.map((h) => h.id))), [empty, found]);
  const hits = useMemo(() => new Map(found.hits.map((h) => [h.id, h.words])), [found]);
  const n = found.hits.length;

  return (
    <div ref={scene} className="pl-se-scene">
      <div className={WRAP}>
        <div role="group" aria-label="What they typed" className="pl-se-crew">
          {SHOPPERS.map(({ bot, types }) => {
            const theirs = query === types;
            return (
              <button
                key={types}
                type="button"
                aria-label={`${bot.name} types ${types}`}
                aria-pressed={theirs}
                onClick={() => {
                  byItself.current = true;
                  script.start((wait) => type(types, wait));
                }}
                className={FOCUS}
              >
                <span>{types}</span>
                <LiveBot seed={bot.seed} color={bot.color} doing={theirs ? "done" : "idle"} look={!theirs} />
              </button>
            );
          })}
        </div>
        <form role="search" onSubmit={(e) => e.preventDefault()} className="pl-se-box">
          <Search aria-hidden strokeWidth={2.25} />
          <input
            aria-label="Search the shop"
            value={query}
            placeholder="Search the shop"
            autoComplete="off"
            autoCapitalize="off"
            spellCheck={false}
            enterKeyHint="search"
            onFocus={(e) => byItself.current && e.target.select()}
            onChange={(e) => {
              byItself.current = false;
              setQuery(e.target.value);
            }}
          />
          {!empty && <button type="button" aria-label="Clear" onClick={(e) => { setQuery(""); e.currentTarget.form?.querySelector("input")?.focus(); }} className={FOCUS}><X aria-hidden /></button>}
        </form>
        <div className="pl-se-shelf" data-empty={empty || undefined}>
          <i aria-hidden /><i aria-hidden /><i aria-hidden />
          <Things label="The shop" places={places} words={(id) => hits.get(id)} under={(id) => `$${thing(id).price}`} />
        </div>
        <p aria-live="polite" className="pl-se-why">
          {empty ? (
            "Fourteen things in a shop. Look for one, badly if you like."
          ) : n ? (
            <><b>{COUNT[n] ?? `${n} things`}, {thing(found.hits[0].id).name.toLowerCase()} first.</b> {because(found)}</>
          ) : (
            <><b>Nothing by that name.</b> A word it doesn’t know can be taught, further down.</>
          )}
        </p>
      </div>
    </div>
  );
}
