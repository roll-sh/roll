import { useLayoutEffect, useRef, useState } from "react";
import { RefreshCw } from "lucide-react";
import { long } from "./queries";
import "./queries.css";

/** Reads a place's answers again, and says how old they are. Written without React. */
export function ReadAgain({ at, read }: { at: number; read: () => Promise<unknown> }) {
  const [asking, ask] = useState(false);
  const text = useRef<HTMLSpanElement>(null);
  // (Its end runs before the ref is cleared; an effect's comes after, with a tick in between.)
  useLayoutEffect(() => {
    const tell = () => {
      const s = (Date.now() - at) / 1000;
      text.current!.textContent = !at ? "" : s < 10 ? "Just read" : `Read ${long(Math.floor(s / 10) * 10)} ago`;
    };
    tell();
    const id = setInterval(tell, 2000);
    return () => clearInterval(id);
  }, [at]);
  return (
    <button
      className="rp-place pg-again"
      title="Read again"
      disabled={asking}
      onClick={() => {
        ask(true);
        void read().finally(() => ask(false));
      }}
    >
      <span ref={text} />
      <RefreshCw data-turning={asking || undefined} />
    </button>
  );
}
