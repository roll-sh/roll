import { useRef, useState } from "react";
import { useByItself, useScript } from "./script";

const OLD = "sk_fake_old_0000";
const NEW = "sk_fake_new_7777";
const HOW_MANY = ["One of four has", "Two of four have", "Three of four have", "All four of them have"];

/** The end of a key, as the dashboard shows one. */
const tail = (key: string) => `••••${key.slice(-4).padStart(4, "•")}`;

/** Four things that use one key: change it at the top, and it changes in all of them. */
export function Once({ record }: { record: (line: string) => void }) {
  const scene = useRef<HTMLElement>(null);
  const field = useRef<HTMLInputElement>(null);
  const script = useScript();
  const [typed, setTyped] = useState(NEW);
  const [key, setKey] = useState(OLD);
  const [before, setBefore] = useState<string | null>(null);
  const [uses, setUses] = useState([OLD, OLD, OLD, OLD]);
  const [turning, setTurning] = useState<readonly number[]>([]);
  const [did, setDid] = useState("Four places, one key. Type a new one above and change it once.");
  /** The first click puts the caret in the field, the next one selects what's there. */
  const entered = useRef(false);

  const change = (to: string, mine: boolean, back = false) => {
    const next = to.trim();
    if (!next) return setDid("Type a value first. A made-up one, please.");
    if (next === key) return setDid("That’s the key they already have. Type another one.");
    setBefore(key);
    setKey(next);
    setTurning([]);
    if (mine) record("you changed `STRIPE_KEY` in production");
    script.start(async (wait) => {
      await Promise.all(
        uses.map(async (_, i) => {
          await wait(120 + i * 230);
          setTurning((t) => [...t, i]);
          await wait(205);
          setUses((u) => u.map((v, j) => (j === i ? next : v)));
          setDid(`${HOW_MANY[i]} the ${back ? "old" : "new"} key${back ? " again" : ""}.`);
          await wait(415);
          setTurning((t) => t.filter((j) => j !== i));
        }),
      );
    });
  };
  useByItself(scene, 2600, () => change(NEW, false));

  const use = (i: number) => (
    <span className="sc-use" data-turning={turning.includes(i) || undefined}>
      <i>{tail(uses[i])}</i>
    </span>
  );
  return (
    <section ref={scene} className="sc-once" aria-labelledby="sc-once-title">
      <form
        className="sc-swap"
        onSubmit={(e) => {
          e.preventDefault();
          change(typed, true);
        }}
      >
        <label>
          <span>STRIPE_KEY=</span>
          <input
            ref={field}
            value={typed}
            onChange={(e) => setTyped(e.target.value)}
            onFocus={() => (entered.current = true)}
            onClick={() => {
              if (entered.current) field.current?.select();
              entered.current = false;
            }}
            maxLength={24}
            autoComplete="off"
            autoCapitalize="off"
            spellCheck={false}
            aria-label="The new value of STRIPE_KEY. Type anything that isn’t a real key."
          />
        </label>
        <button className="sc-go" type="submit">
          Change it
        </button>
      </form>
      <h2 id="sc-once-title">
        The checkout charges cards with {use(0)}. The refund job pays people back with {use(1)}. The nightly report adds it all up with {use(2)}, and Mara’s laptop runs it all with {use(3)}.
      </h2>
      <div className="sc-under">
        <p aria-live="polite">{did}</p>
        <p>
          Start an app with <b>roll run --watch</b> and it restarts with the new value. An app you host on roll can deploy again by itself, if you turn that on.{" "}
          {before && (
            <button
              type="button"
              onClick={() => {
                setTyped(before);
                change(before, true, before === OLD);
              }}
            >
              Go back to the {before === OLD ? "old" : "last"} key
            </button>
          )}
        </p>
      </div>
    </section>
  );
}
