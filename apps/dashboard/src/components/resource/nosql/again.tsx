import { useLayoutEffect, useRef, useState } from "react";
import { RefreshCw } from "lucide-react";
import { lasted } from "../trace";
import "./activity.css";

/** How old what's shown is, and reads it again. Written without React. */
export function Again({ at, read }: { at: number; read: () => Promise<unknown> }) {
  const [asking, ask] = useState(false);
  const text = useRef<HTMLSpanElement>(null);
  // (Its end runs before the ref is cleared; an effect's comes after, with a tick in between.)
  useLayoutEffect(() => {
    const tell = () => {
      const s = (Date.now() - at) / 1000;
      text.current!.textContent = !at ? "" : s < 60 ? "Just read" : `Read ${lasted(Math.floor(s / 60) * 60)} ago`;
    };
    tell();
    const id = setInterval(tell, 2000);
    return () => clearInterval(id);
  }, [at]);
  return (
    <button className="rp-place ns-again" title="Read again" disabled={asking} onClick={() => (ask(true), void read().finally(() => ask(false)))}>
      <span ref={text} />
      <RefreshCw data-turning={asking || undefined} />
    </button>
  );
}
