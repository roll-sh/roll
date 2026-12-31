import { useReducedMotion } from "@roll/brand";
import { Check, Lock } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Portrait } from "@/components/repo/avatar";
import { BOTS } from "../../bots";
import { LiveBot } from "../../building/live-bot";
import { still } from "../../building/ticker";
import { Reveal } from "../../fx";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { Part } from "../kit";
import { PREVIEW } from "./kino";

const WRONG = {
  giant: { what: "the poster", say: "He’s upside down." },
  day: { what: "the day", say: "It’s Saturday, not Satruday." },
  price: { what: "the price", say: "€1200 for one seat?" },
} as const;
type Spot = keyof typeof WRONG;
type Note = { text: string; is: "left" | "asked" | "fixed" };
type Notes = Partial<Record<Spot, Note>>;

/** Rex can be asked for several at once, so each has a wait of its own. */
const pause = (ms: number) => new Promise<void>((go) => void setTimeout(go, still() ? 0 : ms));

/** What's still wrong, by how many notes there are. */
const LEFT = ["Three things are wrong here. Point at one.", "Two more things are wrong. Point at one.", "One more thing is wrong. Can you see it?", "That was all of it. Ask Rex to fix the rest."];
const FIXED: Notes = { day: { text: WRONG.day.say, is: "fixed" } };

/** A cinema ticket with three things wrong on it. Point at one, say so, and Rex puts it right. */
export function PointAtIt() {
  const scene = useRef<HTMLDivElement>(null);
  const field = useRef<HTMLInputElement>(null);
  const script = useScript();
  const reduced = useReducedMotion();
  const [at, setAt] = useState<Spot | null>(null);
  const [text, setText] = useState("");
  const [notes, setNotes] = useState<Notes>({});
  const order = Object.keys(notes) as Spot[];
  const done = order.length === 3 && order.every((s) => notes[s]!.is === "fixed");

  const mark = (spot: Spot, note: Note) => setNotes((n) => ({ ...n, [spot]: note }));
  const leave = (spot: Spot, said: string) => {
    mark(spot, { text: said, is: "left" });
    setAt(null);
  };
  const ask = async (wait: (ms: number) => Promise<void>, spot: Spot, said: string) => {
    mark(spot, { text: said, is: "asked" });
    await wait(1700);
    mark(spot, { text: said, is: "fixed" });
  };
  const point = (spot: Spot) => {
    if (notes[spot]) return;
    setAt(spot);
    setText(WRONG[spot].say);
    requestAnimationFrame(() => field.current?.focus({ preventScroll: true }));
  };

  useByItself(
    scene,
    1200,
    () =>
      script.start(async (wait) => {
        const { say } = WRONG.day;
        setText("");
        setAt("day");
        await wait(700);
        for (let i = 1; i <= say.length; i++) {
          setText(say.slice(0, i));
          await wait(42);
        }
        await wait(700);
        leave("day", say);
        await wait(1300);
        await ask(wait, "day", say);
      }),
    () => {
      script.stop();
      // What it was in the middle of stands as done, so nothing is left hanging.
      setNotes((n) => (n.day?.is === "asked" ? { ...n, ...FIXED } : n));
    },
  );
  useEffect(() => {
    if (reduced) setNotes(FIXED);
  }, [reduced]);

  const spot = (id: Spot, wrong: ReactNode, right: ReactNode) => {
    const note = notes[id];
    return (
      <button type="button" className={`pl-pv-spot ${FOCUS}`} data-spot={id} data-at={at === id || undefined} data-is={note?.is} aria-label={`Something about ${WRONG[id].what}`} aria-pressed={at === id} disabled={!!note} onClick={() => point(id)}>
        <span key={note?.is === "fixed" ? "right" : "wrong"}>{note?.is === "fixed" ? right : wrong}</span>
        {note && <i aria-hidden>{note.is === "fixed" ? <Check strokeWidth={3} /> : order.indexOf(id) + 1}</i>}
        {note?.is === "asked" && <span className="pl-pv-fixer"><LiveBot seed={BOTS.rex.seed} color={BOTS.rex.color} doing="running" /></span>}
      </button>
    );
  };

  return (
    <Part title="Point at what’s wrong." lede="Anyone you send the preview to can leave a note right on it, without an account. It lands on the pull request, where a bot can pick it up.">
      <Reveal>
        <div ref={scene} className="pl-pv-notes">
          <div className="pl-pv-desk">
            <p aria-hidden className="pl-pv-addr"><Lock strokeWidth={2} />{PREVIEW}/ticket</p>
            <div className="pl-pv-ticket">
              {spot("giant", <LiveBot seed={BOTS.clam.seed} color={BOTS.clam.color} className="rotate-180" />, <LiveBot seed={BOTS.clam.seed} color={BOTS.clam.color} />)}
              <div className="pl-pv-print">
                <b>CLAM</b>
                {spot("day", "Satruday", "Saturday")}
                <dl>
                  <div><dt>Starts</dt><dd>22:00</dd></div>
                  <div><dt>Row</dt><dd>4</dd></div>
                  <div><dt>Seat</dt><dd>7</dd></div>
                </dl>
              </div>
              <div className="pl-pv-stub">
                <small>One seat</small>
                {spot("price", "€1200", "€12.00")}
                <span aria-hidden className="pl-pv-code" />
              </div>
            </div>
            <form
              className="pl-pv-write"
              onSubmit={(e) => {
                e.preventDefault();
                if (at && text.trim()) leave(at, text.trim());
              }}
            >
              {at ? (
                <>
                  <input ref={field} value={text} maxLength={80} onChange={(e) => setText(e.target.value)} aria-label={`Your note about ${WRONG[at].what}`} className={FOCUS} />
                  <button type="submit" className={FOCUS}>Leave note</button>
                </>
              ) : (
                <p>{done ? "Nothing left to complain about." : LEFT[order.length]}</p>
              )}
            </form>
          </div>
          <div className="pl-pv-thread">
            <h3>On the pull request</h3>
            <ol aria-live="polite">
              {order.map((id) => {
                const { text: said, is } = notes[id]!;
                return (
                  <li key={id}>
                    <Portrait name="ines" size={32} />
                    <div>
                      <p><b>{said}</b></p>
                      <small>/ticket, {WRONG[id].what}</small>
                      {is === "left" ? (
                        <button type="button" onClick={() => void ask(pause, id, said)} className={FOCUS}>Ask Rex to fix it</button>
                      ) : (
                        <p className="pl-pv-rex">
                          <span><LiveBot seed={BOTS.rex.seed} color={BOTS.rex.color} doing={is === "asked" ? "running" : "done"} /></span>
                          {is === "asked" ? "Rex is on it." : "Fixed. Have another look."}
                        </p>
                      )}
                    </div>
                  </li>
                );
              })}
              {!order.length && <li className="pl-pv-none">No notes yet.</li>}
            </ol>
          </div>
        </div>
      </Reveal>
    </Part>
  );
}
