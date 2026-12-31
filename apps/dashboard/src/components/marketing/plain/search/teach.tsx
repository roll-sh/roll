import { useRef, useState } from "react";
import { LiveBot } from "../../building/live-bot";
import type { Head } from "../../building/head";
import { BOTS, type Bot } from "../../bots";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { Part } from "../kit";
import { Drawn, thing, type ThingId } from "./things";

const ASKED: readonly { bot: Bot; word: string; meant: ThingId }[] = [
  { bot: BOTS.otto, word: "brolly", meant: "umbrella" },
  { bot: BOTS.juno, word: "couch", meant: "sofa" },
  { bot: BOTS.bit, word: "rucksack", meant: "backpack" },
];
/** What it can mean: things whose name is one word. */
const MEANS: readonly ThingId[] = ["sofa", "teapot", "umbrella", "radio", "backpack", "stool"];
const wordOf = (id: ThingId) => thing(id).name.toLowerCase();

/** A word the search has never heard, as big as it goes, and what it means once somebody tells it. */
export function Teach({ taught, teach }: { taught: Readonly<Record<string, string>>; teach: (word: string, means: string) => void }) {
  const scene = useRef<HTMLDivElement>(null);
  const head = useRef<Head>(null);
  const [at, setAt] = useState(0);
  const script = useScript();
  const { bot, word, meant } = ASKED[at];
  const means = taught[word] ? MEANS.find((id) => wordOf(id) === taught[word]) : undefined;
  const right = means === meant;

  const say = (i: number, id: ThingId) => {
    teach(ASKED[i].word, wordOf(id));
    if (id === ASKED[i].meant) head.current?.nod();
    else head.current?.shake();
  };
  useByItself(scene, 2200, () => {
    script.start(async (wait) => {
      say(0, "umbrella");
      await wait(3000);
      setAt(1);
    });
  }, () => script.stop());

  const lines = ASKED.filter((a) => taught[a.word]);
  return (
    <Part at="middle" title="Teach it a word once." lede="Somebody asks for a brolly and nothing comes up. Tell it what they meant, and the next one who asks finds it.">
      <div ref={scene} className="pl-se-teach">
        <div role="group" aria-label="Who is asking" className="pl-se-asking">
          {ASKED.map((a, i) => (
            <button key={a.word} type="button" aria-pressed={i === at} onClick={() => setAt(i)} className={FOCUS}>{a.bot.name} asks for a {a.word}</button>
          ))}
        </div>
        <div className="pl-se-equation">
          <LiveBot key={bot.name} head={head} seed={bot.seed} color={bot.color} doing={right ? "done" : means ? "asking" : "waiting"} look={!means} />
          <p>
            <b>{word}</b>
            <span aria-hidden>=</span><span className="sr-only">means</span>
            {means ? <Drawn key={means} id={means} className="pl-se-meant" /> : <i aria-hidden>?</i>}
            <span className="sr-only">{means ? wordOf(means) : "nothing yet"}</span>
          </p>
        </div>
        <p aria-live="polite" className="pl-se-told">
          {!means ? <><b>Nothing found.</b> What did {bot.name} mean?</> : right ? <><b>{bot.name} has it.</b> Try {word} in the big box at the top, it knows it now.</> : <><b>{bot.name} wanted something else.</b> Pick again.</>}
        </p>
        <div role="group" aria-label={`What ${word} means`} className="pl-se-means">
          {MEANS.map((id) => (
            <button key={id} type="button" aria-pressed={id === means} onClick={() => say(at, id)} className={FOCUS}>
              <Drawn id={id} />
              <span>{thing(id).name}</span>
            </button>
          ))}
        </div>
        <pre className="pl-se-file" tabIndex={0} aria-label="The words, in a file">
          <i>$ cat words.txt</i>{"\n"}
          {lines.length ? lines.map((a) => `${a.word}, ${taught[a.word]}\n`) : "\n"}
          <i>$</i> roll search synonyms put shop words words.txt
        </pre>
      </div>
    </Part>
  );
}
