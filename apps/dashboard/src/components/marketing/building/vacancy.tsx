import { useEffect, useRef, useState, type CSSProperties } from "react";
import { Link } from "@/components/link";
import type { BotColor } from "@/lib/bot-color";
import { SHAPE_KINDS } from "@/lib/bot-shapes";
import { InstallCommand } from "../install";
import type { Head } from "./head";
import { LiveBot } from "./live-bot";
import { HUE } from "./palette";
import { still } from "./ticker";
import { COLORS, EYES, NAMES } from "./window";

const FREE_COLORS = COLORS.filter((c) => c !== "green" && c !== "sky" && c !== "slate");
/** The nth to move in. */
const tenant = (n: number): { seed: string; color: BotColor; name: string } => ({
  seed: `shape_${SHAPE_KINDS[(n * 5) % SHAPE_KINDS.length]}_${EYES[n % EYES.length]}`,
  color: FREE_COLORS[n % FREE_COLORS.length],
  name: NAMES[(n * 7) % NAMES.length],
});

/** The last word: an empty window to put a bot in, and the ways to start. */
export function Vacancy() {
  const [n, setN] = useState(3);
  const [home, setHome] = useState(false);
  const [met, setMet] = useState(false);
  const head = useRef<Head>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  useEffect(() => {
    if (home) head.current?.nod();
  }, [home]);
  const { seed, color, name } = tenant(n);

  const moveIn = () => {
    clearTimeout(timer.current);
    if (!met) {
      setMet(true);
      setHome(true);
      return;
    }
    // The one before goes first.
    setHome(false);
    timer.current = setTimeout(() => {
      setN((v) => v + 1);
      setHome(true);
    }, still() ? 0 : 340);
  };

  return (
    <section className="ab-last" aria-labelledby="agents-start">
      <div aria-hidden className="ab-big ab-left">
        <LiveBot seed="shape_crown_tall" color="green" look />
      </div>
      <div className="ab-big ab-mid" data-empty={!home || undefined} data-met={met || undefined} style={{ "--h": HUE[color][2] } as CSSProperties}>
        <LiveBot seed={seed} color={color} look head={head} />
        <button type="button" className="ab-movein" onClick={moveIn}>
          {met ? "Someone else" : "Put a bot in"}
        </button>
      </div>
      <div aria-hidden className="ab-big ab-right">
        <LiveBot seed="shape_bolt_tall" color="sky" look />
      </div>
      <div className="ab-door night">
        <h2 id="agents-start" aria-live="polite">
          {met ? `${name} just moved in.` : "This window is still empty."}
        </h2>
        <div className="ab-door-act">
          <Link href="/dashboard/agents" className="ab-big-go">
            Get started
          </Link>
          <InstallCommand className="ab-install" />
        </div>
      </div>
    </section>
  );
}
