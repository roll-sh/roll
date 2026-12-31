import { useRef, useState, type CSSProperties } from "react";
import { useByItself, useScript } from "./script";
import { clock } from "./log";

type Env = "development" | "production";
type Who = "mara" | "jonas" | "ines";

const NAME: Record<Who, string> = { mara: "Mara", jonas: "Jonas", ines: "Ines" };
const KEYS: readonly { key: string; value: Record<Env, string> }[] = [
  { key: "STRIPE_KEY", value: { production: "sk_fake_live_7777", development: "sk_fake_test_0000" } },
  { key: "DATABASE_PASSWORD", value: { production: "pretend-password-1", development: "pretend-password-2" } },
  { key: "MAIL_TOKEN", value: { production: "fake-mail-token-A", development: "fake-mail-token-B" } },
  { key: "LOG_LEVEL", value: { production: "warn", development: "debug" } },
];

/** A project's roles as roll has them (docs/members.md): an owner opens everything, a developer what isn't production, a viewer nothing. */
const may = (who: Who, env: Env) => who === "mara" || (who === "jonas" && env === "development");

const says = (who: Who, env: Env) => {
  if (who === "mara") return "Mara runs this project, so every value opens. Each look is written down beside it.";
  if (who === "ines") return "Ines is a viewer. Ines sees which keys there are, and never what’s in them.";
  return may(who, env) ? "Jonas is a developer. The development values are open to Jonas." : "Jonas is a developer. Production stays covered for developers unless you let them in.";
};

/** Who may read what: press somebody's name, and the values that are theirs to see open for as long as you hold it. */
export function Names({ id, record }: { id: string; record: (line: string) => void }) {
  const scene = useRef<HTMLElement>(null);
  const script = useScript();
  const [env, setEnv] = useState<Env>("production");
  const [held, setHeld] = useState<Who | null>(null);
  const [say, setSay] = useState("You made a new key, and it lives in roll now. Press a name and keep it pressed.");
  /** Who looked last at an environment's values, and how often somebody was refused. */
  const [looked, setLooked] = useState<Partial<Record<Env, string>>>({});
  const [refused, setRefused] = useState(0);

  const hold = (who: Who, mine: boolean) => {
    setHeld(who);
    setSay(says(who, env));
    if (!may(who, env)) return setRefused((n) => n + 1);
    setRefused(0);
    setLooked((l) => ({ ...l, [env]: `${NAME[who]} looked at ${clock(Date.now())}` }));
    if (mine) record(`${NAME[who]} read ${KEYS.length} values in ${env}`);
  };
  const letGo = () => {
    script.stop();
    setHeld(null);
  };
  /** Held for somebody: long enough to read what it says. */
  const show = (whos: readonly Who[], mine: boolean) =>
    script.start(async (wait) => {
      for (const who of whos) {
        hold(who, mine);
        await wait(2100);
        setHeld(null);
        await wait(1500);
      }
    });
  useByItself(scene, 2600, () => show(["mara", "jonas", "ines"], false), letGo);

  const open = held !== null && may(held, env);
  const name = (who: Who) => (
    <button
      type="button"
      className="sc-nm"
      data-down={held === who || undefined}
      aria-pressed={held === who}
      onPointerDown={(e) => {
        if (e.button) return;
        e.currentTarget.setPointerCapture(e.pointerId);
        script.stop();
        hold(who, true);
      }}
      onPointerUp={letGo}
      onPointerCancel={letGo}
      onLostPointerCapture={letGo}
      onBlur={letGo}
      onContextMenu={(e) => e.preventDefault()}
      onKeyDown={(e) => {
        if (e.key !== " " && e.key !== "Enter") return;
        e.preventDefault();
        if (e.repeat) return;
        script.stop();
        hold(who, true);
      }}
      onKeyUp={letGo}
      // A screen reader's press has no length of its own.
      onClick={(e) => e.detail === 0 && show([who], true)}
    >
      {NAME[who]}
    </button>
  );

  return (
    <section ref={scene} id={id} className="sc-names" aria-labelledby="sc-names-title">
      <div className="sc-top">
        <h2 id="sc-names-title">
          Hold {name("mara")}, {name("jonas")} <span>or {name("ines")}.</span>
        </h2>
        <p className="sc-say" aria-live="polite">
          {say}
        </p>
      </div>
      <div className="sc-dochead">
        <b>shop</b>
        {(["development", "production"] as const).map((e) => (
          <button
            key={e}
            type="button"
            aria-pressed={env === e}
            onClick={() => {
              letGo();
              setEnv(e);
              setRefused(0);
              setSay(e === "production" ? "These are the values your customers run on." : "Development has values of its own. Hold Jonas again.");
            }}
          >
            {e}
          </button>
        ))}
      </div>
      <ul>
        {KEYS.map(({ key, value }, i) => (
          <li key={key} className="sc-row" data-open={open || undefined} style={{ "--i": i } as CSSProperties}>
            <span>{key}</span>
            {/* Made again for every refusal, so it shakes its head each time. */}
            <span key={refused} className="sc-val" data-no={refused > 0 || undefined}>
              <s>{value[env]}</s>
            </span>
            <em>{looked[env]}</em>
          </li>
        ))}
      </ul>
    </section>
  );
}
