import { useEffect, useMemo, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { AppWindow, ArrowUp, Copy, Ellipsis, RotateCcw, Square, SquareArrowOutUpRight } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { useMarkActions } from "@/components/mark-state";
import { useDraft } from "@/lib/drafts";
import { formatCount } from "@/lib/format-count";
import { copyOrSay } from "@/lib/notice";
import { answerParts, chatCode, citations, type Message, type Source } from "@/lib/search-chat";
import { defaultConfig, LANGUAGES, needsEmbedding, type Language } from "@/lib/search-playground";
import { Pick } from "../settings";
import { Button, Heard, Say } from "../states";
import { answer, ENDS, LOOKS, saysOf, type Settings } from "./ask";
import { AskFromApps } from "./ask-apps";
import { embedder } from "./compare";
import { CODE } from "./compare-place";
import { useRecorded, useSearch, why } from "./data";
import { sentTo, type Endpoint } from "./models";
import { requestOf, useOffer, Way, WayBelow } from "./way";
import { GAP, startsOf } from "./ask-questions";
import { Begin } from "./which";
import "../nosql/tables.css";
import "./ask.css";

type Asked = { id: number; question: string; found?: Source[]; left: number; says: string; prompt?: Message[]; end?: string; tokens?: number; wrong?: string };
const going = (a: Asked) => a.end === undefined && a.wrong === undefined;

/** Questions to an index, answered by a model from its documents only. Nothing is sent until somebody asks. */
export default function Ask({ index, visit, models }: { index?: string; visit: (index: string) => void; models?: () => void }) {
  return index ? <Of key={index} index={index} models={models} /> : <Begin title="Ask an index" says="Type a question, and a model answers it from the documents that fit, saying which ones." visit={visit} />;
}

function Of({ index, models }: { index: string; models?: () => void }) {
  const has = useOffer(index);
  return (
    <Heard of={{ ...has.made, value: has.models && has.offer }} what="its fields">
      {() => {
        const able = has.models!.all.filter((m) => m.task_type === "chat_completion");
        if (has.models!.wrong) return <Say title="Couldn't read the models">{has.models!.wrong}</Say>;
        if (!able.length)
          return (
            <Say title="No model answers questions yet" action={models && <Button data-main onClick={models}>Set up a model</Button>}>
              Add one of a provider you have a key for, like OpenAI, Anthropic or Mistral.
            </Say>
          );
        return <Talk index={index} has={has} able={able} models={models} />;
      }}
    </Heard>
  );
}

function Talk({ index, has, able, models }: { index: string; has: ReturnType<typeof useOffer>; able: Endpoint[]; models?: () => void }) {
  const recorded = useRecorded();
  const { cluster: c } = useSearch();
  const { play, setState: mark } = useMarkActions();
  const offer = has.offer!;
  const usual = useMemo(() => defaultConfig(has.meanings.length ? "hybrid" : "keyword", offer, has.meanings), [has.meanings, offer]);
  const [now, set] = useDraft<Settings>(`ask:${c.id}:${index}`, () => ({ model: able[0].inference_id, instructions: "", cfg: usual }));
  const model = able.find((m) => m.inference_id === now.model) ?? able[0];
  const settings = { ...now, model: model.inference_id };
  const [typed, type] = useDraft(`asks:${c.id}:${index}`, () => "");
  const [all, put] = useState<Asked[]>([]);
  const [apps, show] = useState(false);
  const says = useMemo(() => saysOf(now.cfg, offer), [now.cfg, offer]);
  const starts = useMemo(() => startsOf(says), [says]);
  const embed = useMemo(() => embedder(c.id), [c.id]);
  const running = useRef<AbortController | null>(null);
  const next = useRef(0);
  const list = useRef<HTMLOListElement>(null);
  const field = useRef<HTMLTextAreaElement>(null);
  /** Whoever scrolled up reads there: what comes doesn't pull them down. */
  const below = useRef(true);
  const busy = all.some(going);
  useEffect(() => () => running.current?.abort(), []);
  useEffect(() => {
    const box = list.current?.parentElement;
    if (box && below.current) box.scrollTop = box.scrollHeight;
  }, [all]);

  const ask = async (question: string, before = all) => {
    if (busy || !question.trim()) return;
    const id = next.current++;
    const change = (to: (a: Asked) => Partial<Asked>) => put((l) => l.map((a) => (a.id === id ? { ...a, ...to(a) } : a)));
    const stop = (running.current = new AbortController());
    below.current = true;
    put([...before, { id, question: question.trim(), left: 0, says: "" }]);
    mark("thinking");
    try {
      const said = before.filter((a) => a.says && a.end !== undefined).map((a) => ({ question: a.question, answer: a.says }));
      await answer({ cluster: c.id, index, settings, says, before: said, question: question.trim(), embed, signal: stop.signal }, (t) => {
        if ("found" in t) change(() => ({ found: t.found, left: t.left, prompt: t.prompt }));
        else if ("text" in t) change((a) => ({ says: a.says + t.text }));
        else change(() => t);
      });
      play([["success", 1400]]);
    } catch (e) {
      if (stop.signal.aborted) {
        change(() => ({ end: "stopped" }));
        mark("idle");
      } else {
        change(() => ({ wrong: why(e) }));
        play([["error", 1200]]);
      }
    }
  };
  /** One of the questions, with what's missing marked, to be typed over. */
  const begin = (question: string) => {
    flushSync(() => type(question));
    const at = question.indexOf(GAP);
    field.current?.focus();
    field.current?.setSelectionRange(at, at + GAP.length);
  };
  const send = () => {
    if (busy || !typed.trim()) return;
    if (starts.includes(typed)) return begin(typed);
    void ask(typed);
    type("");
  };
  const last = all.at(-1);
  const request = requestOf(now.cfg, index, last?.question ?? typed, LOOKS);
  const copy = (l: Language) => request && void copyOrSay(chatCode(l, { search: request, question: last?.question ?? typed, inferenceId: model.inference_id, instructions: now.instructions, fields: says, embed: needsEmbedding(now.cfg), prompt: last?.prompt }, { url: c.url, flavor: c.flavor }));
  const way = { cfg: now.cfg, change: (cfg: Settings["cfg"]) => set((s) => ({ ...s, cfg })), index, offer, meanings: has.meanings };
  return (
    <>
      <div className="se-how">
        <Pick plain label="Answered by" value={model.inference_id} options={able.map((m) => [m.inference_id, m.inference_id] as const)} onChange={(to) => set((s) => ({ ...s, model: to }))} />
        <Way {...way} query={typed} size={LOOKS} name="How it searches" usual={usual} />
        <Popover>
          <PopoverTrigger className="ls-pick" data-plain="">
            {now.instructions.trim() ? "With instructions" : "Instructions"}
          </PopoverTrigger>
          <PopoverPopup align="start" className="se-tell">
            <div>
              <label>
                What the model should mind
                <textarea className="ls-text" data-words="" rows={5} maxLength={8000} autoFocus placeholder="Answer in two sentences, for a customer" value={now.instructions} onChange={(e) => set((s) => ({ ...s, instructions: e.target.value }))} />
              </label>
              <p>It already answers from the documents only and says which ones. Whoever asks can get it to repeat these, so write nothing secret.</p>
            </div>
          </PopoverPopup>
        </Popover>
        <span />
        <button className="rp-place" aria-expanded={apps} title="Ask it from an app" onClick={() => show(!apps)}>
          <AppWindow />
          <span className="se-long">Use it in an app</span>
        </button>
        <Menu>
          <MenuTrigger className="rp-place rp-more" aria-label="More" title="More">
            <Ellipsis />
          </MenuTrigger>
          <MenuPopup align="end">
            <MenuItem disabled={!all.length || busy} onClick={() => (put([]), field.current?.focus())}>
              <RotateCcw />
              Start again
            </MenuItem>
            <MenuSeparator />
            {LANGUAGES.map((l) => (
              <MenuItem key={l} disabled={!request} onClick={() => copy(l)}>
                <Copy />
                {`Copy as ${CODE[l]}`}
              </MenuItem>
            ))}
          </MenuPopup>
        </Menu>
      </div>
      <div className="ns-rowsof">
        <div className="se-talk" data-new={!all.length || undefined}>
          <WayBelow {...way} models={models} send={send} />
          <div
            onScroll={(e) => {
              const box = e.currentTarget;
              below.current = box.scrollHeight - box.scrollTop - box.clientHeight < 40;
            }}
          >
            {all.length ? (
              <ol ref={list} aria-live="polite" aria-busy={busy}>
                {all.map((a, i) => (
                  <One key={a.id} of={a} index={index} again={i === all.length - 1 && !busy ? () => void ask(a.question, all.slice(0, -1)) : undefined} />
                ))}
              </ol>
            ) : (
              <p>{`What do you want to know from ${index}?`}</p>
            )}
          </div>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              send();
            }}
          >
            <textarea
              ref={field}
              autoFocus
              rows={1}
              aria-label="Question"
              placeholder={all.length ? "Ask something else" : "Type a question"}
              value={typed}
              maxLength={4000}
              onChange={(e) => type(e.target.value)}
              onKeyDown={(e) => {
                if (e.key !== "Enter" || e.shiftKey || e.nativeEvent.isComposing) return;
                e.preventDefault();
                send();
              }}
            />
            {busy ? (
              <button type="button" aria-label="Stop" title="Stop" onClick={() => running.current?.abort()}>
                <Square />
              </button>
            ) : (
              <button type="submit" data-main="" aria-label="Ask" title="Ask" disabled={!typed.trim()}>
                <ArrowUp />
              </button>
            )}
          </form>
          {!all.length && starts.length > 0 && (
            <ul className="se-questions" aria-label="Questions to begin with">
              {starts.map((q) => (
                <li key={q}>
                  <button onClick={() => begin(q)}>{q}</button>
                </li>
              ))}
            </ul>
          )}
        </div>
        {apps && <AskFromApps key={c.id} index={index} now={settings} offer={offer} names={has.fields!.map((f) => f.name)} question={last?.question ?? typed} take={set} close={() => show(false)} />}
      </div>
      <footer className="ns-foot">
        <span>{`The question and the documents found go to ${sentTo(model)}.`}</span>
        <span className="ns-kept">{recorded}</span>
      </footer>
    </>
  );
}

function One({ of: a, index, again }: { of: Asked; index: string; again?: () => void }) {
  const [open, show] = useState<number>();
  const sources = useRef<HTMLUListElement>(null);
  const count = a.found?.length ?? 0;
  const cited = useMemo(() => citations(a.says, count), [a.says, count]);
  const on = going(a);
  const see = (n: number) => {
    show(n);
    const row = sources.current?.children[n - 1];
    row?.scrollIntoView({ block: "nearest", behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth" });
    row?.querySelector("button")?.focus({ preventScroll: true });
  };
  return (
    <li>
      <h3>{a.question}</h3>
      {on && !a.says && (
        <p>
          <span className="shimmer">{a.found ? `Reading ${count} ${count === 1 ? "document" : "documents"}` : `Looking in ${index}`}</span>
        </p>
      )}
      {a.says && (
        <p className={on ? "caret" : undefined}>
          {answerParts(a.says, count).map((p, i) =>
            p.kind === "text" ? (
              p.text
            ) : (
              <button key={i} aria-label={`Document ${p.n}`} title={a.found![p.n - 1].title ?? a.found![p.n - 1].id} onClick={() => see(p.n)}>
                {p.n}
              </button>
            ),
          )}
        </p>
      )}
      {a.wrong ? (
        <p role="alert">{a.wrong}</p>
      ) : a.end === "stopped" ? (
        <p data-note="">Stopped.</p>
      ) : a.end && ENDS[a.end] ? (
        <p data-note="">{ENDS[a.end]}</p>
      ) : (
        a.end && a.says && !cited.length && <p data-note="">It names no document for this, so check it yourself.</p>
      )}
      {again && (a.wrong || a.end === "stopped") && (
        <Button onClick={again}>
          <RotateCcw />
          Ask again
        </Button>
      )}
      {count > 0 && (
        <ul ref={sources} aria-label="Documents it was given">
          {a.found!.map((s) => (
            <li key={s.n} data-cited={on || cited.includes(s.n) || undefined}>
              <button aria-expanded={open === s.n} onClick={() => show(open === s.n ? undefined : s.n)}>
                <i>{s.n}</i>
                <strong>{s.title ?? s.id}</strong>
                <span>{s.passages[0]}</span>
              </button>
              {open === s.n && (
                <div>
                  {s.passages.map((p, i) => (
                    <p key={i}>{p}</p>
                  ))}
                  <p>
                    <code>{`${s.index} / ${s.id}`}</code>
                    {s.url && (
                      <a href={s.url} target="_blank" rel="noopener noreferrer nofollow">
                        Open its page
                        <SquareArrowOutUpRight />
                      </a>
                    )}
                  </p>
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
      {!on && (a.left > 0 || a.tokens) && <small>{[a.left > 0 && `${a.left} more found and not sent`, a.tokens && `${formatCount(a.tokens)} tokens, billed by the model's provider`].filter(Boolean).join(" · ")}</small>}
    </li>
  );
}
