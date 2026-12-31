import { useRef, useState, type CSSProperties } from "react";
import { BOTS } from "../../bots";
import { LiveBot } from "../../building/live-bot";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { MAIN, Part } from "../kit";
import { board, MOVES, type Kind } from "./moves";

const LAST = MOVES.length;
const FOOT = "M11 40.5c0-3 2-4.5 4.5-4.5h14c2.5 0 4.5 1.5 4.5 4.5z";
/** The pieces, from the same few shapes: each on the same foot. */
const SHAPES: Record<Kind, string> = {
  p: "M22.5 11a6 6 0 0 1 3.900 10.5c3 2 4 8 5.100 13h-18c1.100-5 2.100-11 5.100-13A6 6 0 0 1 22.5 11z",
  r: "M12.5 9h4.5v3.5h3.250V9h4.5v3.5H28V9h4.5v8l-3 3 1.5 14.5h-17L15.5 20l-3-3z",
  n: "M14 34.5c.5-7 6-9 6.5-14l-6 3.5c-2 1.200-4.5-1-3.5-3.5 2-5 5-9.5 9.5-11l1-3.5 3.5 3.5C31 11.5 33 21 32 34.5z",
  b: "M22.5 5.5a2.600 2.600 0 0 1 1.900 4.400c4 3 6.100 6.600 6.100 10.100 0 3-1.5 5-3.5 6.5l2.5 8h-14l2.5-8c-2-1.5-3.5-3.5-3.5-6.5 0-3.5 2.100-7.100 6.100-10.100a2.600 2.600 0 0 1 1.900-4.400z",
  q: "M9.5 12.5l6.5 7 1.5-11 5 9.5 5-9.5 1.5 11 6.5-7-4.5 22h-17z",
  k: "M20.750 4.5h3.5v3h3v3.5h-3v3c5-1.5 10.250.5 10.250 6 0 5-3.5 8.5-5 14.5h-14c-1.5-6-5-9.5-5-14.5 0-5.5 5.250-7.5 10.250-6v-3h-3V7.5h3z",
};
const SQUARES = Array.from({ length: 64 }, (_, i) => i);

/** One game kept as its moves, and a bot that can start reading it again at any of them. */
export function Game() {
  const scene = useRef<HTMLDivElement>(null);
  const [read, setRead] = useState(LAST);
  const [ran, setRan] = useState("");
  const script = useScript();
  const last = read ? MOVES[read - 1] : null;

  const play = (from: number) => {
    setRan(from ? `--to ${from}` : "--to earliest");
    setRead(from);
    script.start(async (wait) => {
      await wait(700);
      for (let n = from + 1; n <= LAST; n++) {
        setRead(n);
        await wait(430);
      }
    });
  };
  /** Holds it at a move, for looking at. */
  const hold = (n: number) => {
    script.stop();
    setRead(n);
  };
  useByItself(scene, 900, () => play(0), () => script.stop(), 0.5);

  const waiting = read === LAST;
  return (
    <Part
      title="Start again from any move."
      lede="Reading takes nothing out of a stream. Here’s one with a game of chess in it, 33 moves. Send Clam back to the first one and the whole game happens again, in the same order."
    >
      <div ref={scene} className="pl-st-game">
        <div role="img" aria-label={`The board after ${read} of ${LAST} moves`} className="pl-st-board">
          {SQUARES.map((i) => {
            const name = `${"abcdefgh"[i % 8]}${8 - Math.floor(i / 8)}`;
            return <i key={i} data-dark={(i + Math.floor(i / 8)) % 2 || undefined} data-moved={name === last?.from || name === last?.to || undefined} />;
          })}
          {board(read).map(({ id, kind, white, on }) => (
            <svg key={id} viewBox="0 0 45 45" data-white={white || undefined} data-taken={!on || undefined} style={{ "--x": on ? on.charCodeAt(0) - 97 : 0, "--y": on ? 8 - Number(on[1]) : 0 } as CSSProperties}>
              <path d={SHAPES[kind]} />
              <path d={FOOT} />
              {kind === "n" && <circle cx="21.5" cy="15" r="1.5" className="pl-st-eye" />}
            </svg>
          ))}
        </div>
        <div className="pl-st-sheet">
          <div className="pl-st-reader">
            <LiveBot seed={BOTS.clam.seed} color={BOTS.clam.color} doing={waiting ? "done" : "reading"} look={waiting} />
            <p aria-live="off">
              <b className="tabular-nums">{read === 0 ? "Clam hasn’t read any of it." : waiting ? "Clam has read all of it." : `Clam has read ${read} of ${LAST}.`}</b>
              <span>{waiting ? "It’s waiting for the next move." : "The rest is still there."}</span>
            </p>
          </div>
          <ol aria-hidden className="pl-st-moves">
            {MOVES.map(({ says }, i) => (
              <li key={i} data-read={i < read || undefined} data-at={i === read - 1 || undefined} onClick={() => hold(i + 1)}>
                <span>{i}</span>
                {says}
              </li>
            ))}
          </ol>
          <input
            type="range" min={0} max={LAST} value={read} onChange={(e) => hold(Number(e.target.value))}
            aria-label="How much of the game Clam has read" aria-valuetext={`${read} of ${LAST} moves`} className={`pl-st-range ${FOCUS}`}
            style={{ "--at": read / LAST } as CSSProperties}
          />
          <div className="flex flex-wrap items-center gap-2.5">
            <button type="button" onClick={() => play(waiting ? 0 : read)} className={MAIN}>{waiting ? "From the first move" : "Read on from here"}</button>
          </div>
          <p className="pl-st-ran"><code>roll stream reset games clam --topic opera {ran || "--to earliest"}</code></p>
        </div>
      </div>
      <p className="mt-10 max-w-[44rem] text-[14px] leading-relaxed text-pretty text-muted">
        Good for the day you find a mistake in your code: fix it, go back to before it, and read the same events again. A stream keeps them for seven days unless you tell it how long, and for good if you like.
      </p>
    </Part>
  );
}
