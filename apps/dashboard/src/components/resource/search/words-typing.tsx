import { useEffect, useRef, useState } from "react";
import { Ban, Eye, RefreshCw, SquareTerminal, Undo2, X } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { formatCount } from "@/lib/format-count";
import { blockUpdate, completionOptions, completionRequest, normalizeQuery, relative, SUGGEST, unblockUpdate, type SuggestionsStatus } from "@/lib/search-suggestions";
import { CopyButton } from "../copy";
import { PlaceTools } from "../named";
import { theLast } from "../nosql/data";
import { Folded } from "../settings";
import { Button } from "../states";
import { engine, indexesPath, madePath, useRecorded, useSearch, why } from "./data";
import { useOnce } from "./once";
import { asksFor } from "./words";

/** What an index suggests while somebody types: made by roll from what people search for in it. */
export function Typing({ index }: { index: string }) {
  const recorded = useRecorded();
  const { cluster: c, can, write } = useSearch();
  const at = `${indexesPath(c.id)}/${encodeURIComponent(index)}/suggestions`;
  /** Without the words, which somebody asks for: how many and since when is there for everybody. */
  const count = async () => ({ ...(await engine<SuggestionsStatus>("GET", `${at}?text=false`)), suggestions: [] });
  const [s, set, waiting] = useOnce<SuggestionsStatus>(at, count);
  const [words, open] = useState(false);
  const [busy, work] = useState("");
  const [wrong, say] = useState("");
  const [said, tell] = useState<{ text: string; undo?: () => void }>();
  const [never, type] = useState("");
  if (!s) return <div className="se-words-wait">{waiting}</div>;
  const read = (text = words) => (text ? engine<SuggestionsStatus>("GET", at) : count());
  const run = async (what: string, act: () => Promise<void>) => {
    work(what);
    say("");
    tell(undefined);
    try {
      await act();
    } catch (e) {
      say(why(e));
      set(await read().catch(() => s));
    }
    work("");
  };
  /** Changes a setting, and makes them again so that it counts at once. */
  const change = (settings: Record<string, unknown>, again = true) => async () => {
    await engine("PUT", `${madePath(c.id, index)}/settings`, settings);
    if (again) await engine("POST", `${at}/rebuild${words ? "" : "?text=false"}`, {});
    set(await read());
  };
  const allow = (term: string, prefix: boolean) => run("never", change(unblockUpdate(s.config, term, prefix)));
  const block = (term: string, prefix = false) =>
    run("never", async () => {
      const t = normalizeQuery(term);
      const before = prefix ? s.config.block_prefix : s.config.block;
      await change(blockUpdate(s.config, t, prefix))();
      type("");
      if (!before.includes(t)) tell({ text: prefix ? `Nothing that begins with ${t} is suggested any more.` : `${t} isn't suggested any more.`, undo: () => void run("never", change({ [prefix ? SUGGEST.blockPrefix : SUGGEST.block]: before.length ? before : null })) });
    });
  const last = s.last_build;
  const cfg = s.config;
  const blocked = [...cfg.block.map((t) => [t, false] as const), ...cfg.block_prefix.map((t) => [t, true] as const)];
  const most = Math.max(1, ...s.suggestions.map((r) => r.weight));
  return (
    <>
      <PlaceTools>
        {s.enabled && can.contents && !words && !!last?.count && (
          <button className="rp-place" disabled={!!busy} title={recorded} onClick={() => void run("open", async () => (set(await read(true)), open(true)))}>
            <Eye />
            {busy === "open" ? "Reading" : "Show the words"}
          </button>
        )}
        {s.enabled && can.change && (
          <button className="rp-place" disabled={!!busy} onClick={() => void run("make", async () => (await engine("POST", `${at}/rebuild?text=false`, {}), set(await read()), tell({ text: "They're up to date." })))}>
            <RefreshCw />
            {busy === "make" ? "Making them" : "Make them now"}
          </button>
        )}
      </PlaceTools>
      <div className="ns-rowsof">
        <div className="se-models se-words">
          <div>
            <section>
              <label className="se-words-on">
                <span>
                  <strong>{`Suggest while somebody types in ${index}`}</strong>
                  <small>
                    {s.enabled
                      ? last?.at
                        ? `${formatCount(last.count)} suggestions, made ${relative(last.at)}${s.next_at ? ` and again ${relative(s.next_at)}` : ""}.`
                        : "The first ones are made soon."
                      : `Made from what was searched for at least ${cfg.min_count} times in the last ${theLast(cfg.lookback_ms / 1000)} and found something. What was searched for less often is never shown to anybody.`}
                  </small>
                </span>
                <Switch size="sm" checked={busy === "on" ? !s.enabled : s.enabled} disabled={!can.change || !!busy} onCheckedChange={(to) => void run("on", change({ [SUGGEST.enabled]: to || null }, to))} />
              </label>
              {!s.enabled && !!last?.count && <p data-none="">{`No new ones are made. Apps still get the ${formatCount(last.count)} from before, until ${cfg.index} is deleted among the indexes.`}</p>}
            </section>
            {(wrong || last?.error) && <p role="alert">{wrong || last?.error}</p>}
            {said && (
              <p role="status" className="se-words-said">
                {said.text}
                {said.undo && (
                  <button disabled={!!busy} onClick={said.undo}>
                    <Undo2 />
                    Undo
                  </button>
                )}
              </p>
            )}
            {s.enabled && words && (
              <section>
                <header>
                  <div>
                    <h2>Suggested most</h2>
                    {recorded && <p>{recorded}</p>}
                  </div>
                </header>
                <ul className="se-same" data-weighed="">
                  {s.suggestions.map((r) => (
                    <li key={r.query}>
                      <div>
                        <span>{r.query}</span>
                        <i aria-hidden>
                          <i style={{ transform: `scaleX(${Math.max(0.02, r.weight / most)})` }} />
                        </i>
                        <small>{`${formatCount(r.searches)} ${r.searches === 1 ? "search" : "searches"}`}</small>
                      </div>
                      {can.change && (
                        <button className="ls-remove" disabled={!!busy} aria-label={`Never suggest ${r.query}`} title="Never suggest it" onClick={() => void block(r.query)}>
                          <Ban />
                        </button>
                      )}
                    </li>
                  ))}
                </ul>
                {!s.suggestions.length && <p data-none="">Nothing was searched for often enough yet.</p>}
              </section>
            )}
            {s.enabled && !!last?.count && can.contents && <Try alias={cfg.index} />}
            {s.enabled && (can.contents ? can.change || blocked.length > 0 : false) && (
              <section>
                <header>
                  <div>
                    <h2>Never suggested</h2>
                    <p>For names, bad words, or something you stopped selling.</p>
                  </div>
                </header>
                {blocked.length > 0 && (
                  <ul className="se-never">
                    {blocked.map(([t, prefix]) => (
                      <li key={`${prefix}${t}`}>
                        {prefix ? `${t}…` : t}
                        {can.change && (
                          <button aria-label={`Suggest ${t} again`} title="Suggest it again" disabled={!!busy} onClick={() => void allow(t, prefix)}>
                            <X />
                          </button>
                        )}
                      </li>
                    ))}
                  </ul>
                )}
                {can.change && (
                  <form
                    className="se-words-add"
                    onSubmit={(e) => {
                      e.preventDefault();
                      if (normalizeQuery(never) && !busy) void block(never);
                    }}
                  >
                    <input className="ls-text" data-words="" aria-label="Never suggest" placeholder="What should never show" autoComplete="off" value={never} onChange={(e) => type(e.target.value)} />
                    <Button type="submit" disabled={!!busy || !normalizeQuery(never)}>
                      {busy === "never" ? "Saving" : "Only this"}
                    </Button>
                    <Button type="button" disabled={!!busy || !normalizeQuery(never)} onClick={() => void block(never, true)}>
                      All that begins with it
                    </Button>
                  </form>
                )}
              </section>
            )}
            {s.enabled && (
              <Folded title="What your app sends at each letter">
                <div className="ns-code">
                  <pre tabIndex={0}>{asksFor(cfg.index)}</pre>
                  <div>
                    <CopyButton text={asksFor(cfg.index)} plain className="rp-place" />
                    {can.contents && (
                      <button className="rp-place" title="It's only written there. You run it" onClick={() => write(asksFor(cfg.index))}>
                        <SquareTerminal />
                        Write it in Console
                      </button>
                    )}
                  </div>
                </div>
                <p>{`A page in a browser can ask with a key that only reads ${cfg.index}, made in Settings.`}</p>
              </Folded>
            )}
          </div>
        </div>
      </div>
    </>
  );
}

/** Types into it as somebody would in an app. */
function Try({ alias }: { alias: string }) {
  const { cluster: c } = useSearch();
  const [text, type] = useState("");
  const [has, set] = useState<{ of: string; all: string[] }>();
  const [wrong, say] = useState("");
  const turn = useRef(0);
  useEffect(() => {
    const mine = ++turn.current;
    say("");
    if (!text.trim()) return set(undefined);
    const wait = setTimeout(() => {
      engine("POST", `${madePath(c.id, alias)}/search`, completionRequest(text)).then(
        (r) => mine === turn.current && set({ of: text, all: completionOptions(r).map((o) => o.text) }),
        (e) => mine === turn.current && say(why(e)),
      );
    }, 180);
    return () => clearTimeout(wait);
  }, [text, alias, c.id]);
  return (
    <section>
      <header>
        <div>
          <h2>Try it</h2>
          <p>Type the beginning of something, as people do in your app.</p>
        </div>
      </header>
      <input className="ls-text" data-words="" aria-label="The beginning of something" placeholder="rain" autoComplete="off" value={text} onChange={(e) => type(e.target.value)} />
      {wrong && <p role="alert">{wrong}</p>}
      {has && (
        <ul className="se-same" aria-live="polite">
          {has.all.map((t) => (
            <li key={t}>
              <div>
                <span>
                  {t.toLowerCase().startsWith(has.of.toLowerCase()) ? (
                    <>
                      <i>{t.slice(0, has.of.length)}</i>
                      {t.slice(has.of.length)}
                    </>
                  ) : (
                    t
                  )}
                </span>
              </div>
            </li>
          ))}
          {!has.all.length && <li data-none="">Nothing that&apos;s suggested begins with that.</li>}
        </ul>
      )}
    </section>
  );
}
