import { useRef, useState, type FormEvent } from "react";
import { useByItself, useScript } from "../../secrets-page/script";
import { MAIN, Part } from "../kit";

const FIRST = 1042;
const START = ["a wool hat", "one odd sock"];
/** When the first of them was written. */
const THEN = 1798718400000;
/** Three ways to read one topic, each as it prints a message (crates/roll-cli/src/stream.rs, crates/stream-broker/src/http/data.rs). */
const WAYS: readonly { name: string; run: string; prints: (value: string, offset: number) => string }[] = [
  { name: "The roll command", run: "roll stream consume shop orders --follow", prints: (v, n) => `0:${n}  ∅  ${v}` },
  { name: "Plain HTTP", run: `curl -N -H "Authorization: Bearer $KEY" $STREAM/topics/orders/tail`, prints: (v, n) => `data: {"partition":0,"offset":${n},"timestamp":${THEN + (n - FIRST) * 4070},"key":null,"value":${JSON.stringify(v)}}` },
  { name: "Any Kafka client", run: "kafka-console-consumer.sh --bootstrap-server $KAFKA --consumer.config shop.properties --topic orders", prints: (v) => v },
];

/** Something to write, and three programs that all read it at once. */
export function Say() {
  const scene = useRef<HTMLDivElement>(null);
  const [text, setText] = useState("");
  const [said, setSaid] = useState<readonly string[]>(START);
  const script = useScript();
  const send = (what: string) => {
    if (!what.trim()) return;
    setSaid((all) => [...all, what.trim()]);
    setText("");
  };
  useByItself(scene, 900, () => {
    script.start(async (wait) => {
      const what = "a pair of blue socks";
      for (let n = 1; n <= what.length; n++) {
        setText(what.slice(0, n));
        await wait(55);
      }
      await wait(500);
      send(what);
    });
  }, () => script.stop());

  return (
    <Part at="middle" title="Kafka, or just a web request." lede="The clients and tools made for Kafka connect to a stream as they are. If you don’t have any, a web request does it too. Send something and watch it come out of all three.">
      <div ref={scene}>
        <form
          className="pl-st-say"
          onSubmit={(e: FormEvent) => {
            e.preventDefault();
            send(text);
          }}
        >
          <input value={text} onChange={(e) => setText(e.target.value)} maxLength={48} placeholder="What was sold?" aria-label="A message for the stream" autoComplete="off" />
          <button type="submit" className={MAIN}>Send</button>
        </form>
        <ul className="pl-st-ways">
          {WAYS.map(({ name, run, prints }) => (
            <li key={name}>
              <h3>{name}</h3>
              <p><i>$</i> {run}</p>
              <ol aria-label={`What ${name} prints`}>
                {said.map((s, i) => [s, i] as const).slice(-5).map(([s, i]) => <li key={i} data-new={i >= START.length || undefined}>{prints(s, FIRST + i)}</li>)}
              </ol>
            </li>
          ))}
        </ul>
      </div>
    </Part>
  );
}
