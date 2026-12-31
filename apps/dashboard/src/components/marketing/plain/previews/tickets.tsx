import { useReducedMotion } from "@roll/brand";
import { MailX } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useInView } from "../../in-view";
import { useByItself, useScript } from "../../secrets-page/script";
import { MAIN, Part, QUIET } from "../kit";
import { Hall } from "./hall";
import { ACROSS, botFor, count, LATECOMERS, real, SEATS, type Sitter } from "./seats";

const sit = (hall: Sitter[], i: number): Sitter[] => (hall[i] ? hall : hall.with(i, botFor(i)));

/** Two halls: the preview's, for you to fill, and the real one, which goes on selling. */
export function Tickets() {
  const scene = useRef<HTMLDivElement>(null);
  const inView = useInView(scene);
  const script = useScript();
  const reduced = useReducedMotion();
  const [late, setLate] = useState(0);
  const [hall, setHall] = useState<Sitter[]>(() => real());
  const bots = count(hall, "bots");
  // The buttons are outside the scene, so it doesn't hear of them itself.
  const pressed = useRef(false);
  const full = !hall.includes(null);

  // From the middle outwards, as many as it takes.
  const fill = (most = SEATS) =>
    script.start(async (wait) => {
      const free = [...Array(SEATS).keys()].filter((i) => !hall[i]).sort((a, b) => Math.abs((a % ACROSS) - 4.5) + (ACROSS - Math.floor(a / ACROSS)) * 0.4 - Math.abs((b % ACROSS) - 4.5) - (ACROSS - Math.floor(b / ACROSS)) * 0.4);
      for (const i of free.slice(0, most)) {
        setHall((h) => sit(h, i));
        await wait(38);
      }
    });
  useByItself(scene, 900, () => !pressed.current && fill(17), () => script.stop());
  useEffect(() => {
    if (reduced) setHall(real().map((s, i) => s ?? botFor(i)));
  }, [reduced]);
  useEffect(() => {
    if (!inView || reduced || late >= LATECOMERS) return;
    const t = setTimeout(() => setLate(late + 1), 4200);
    return () => clearTimeout(t);
  }, [inView, reduced, late]);

  return (
    <Part
      title="Buy every seat."
      lede="A preview has a copy of your data to itself. Sell out the hall in it, and the real one won’t know."
      aside={
        <div className="flex flex-wrap gap-2.5">
          <button
            type="button"
            disabled={full}
            onClick={() => {
              pressed.current = true;
              fill();
            }}
            className={`${MAIN} disabled:opacity-45`}
          >
            Take every seat
          </button>
          <button
            type="button"
            onClick={() => {
              pressed.current = true;
              script.stop();
              setHall(real(late));
            }}
            className={QUIET}
          >
            Copy it again
          </button>
        </div>
      }
    >
      <div ref={scene} className="pl-pv-halls">
        <figure>
          <Hall hall={hall} take={(i) => setHall((h) => sit(h, i))} label="Seats in the preview" />
          <figcaption>
            <b>The preview’s hall</b>
            <span aria-live="polite">{full ? "Sold out." : bots ? `${bots} seats sold to bots.` : "As it was in the real one a moment ago. Take a seat."}</span>
            <span className="pl-pv-caught"><MailX aria-hidden />{bots === 1 ? "1 mail" : `${bots} mails`} caught, none sent</span>
          </figcaption>
        </figure>
        <figure data-real>
          <Hall hall={real(late)} label={`The real hall: ${count(real(late), "people")} of ${SEATS} seats sold`} />
          <figcaption>
            <b>The real hall</b>
            <span>{count(real(late), "people")} seats sold to people.</span>
          </figcaption>
          <p className="pl-pv-small">Redis, search and a Neon database can be copied today. roll’s own Postgres will be too, once it opens.</p>
        </figure>
      </div>
    </Part>
  );
}
