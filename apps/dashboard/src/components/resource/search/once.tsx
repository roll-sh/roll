import { useEffect, useRef, useState, type ReactNode } from "react";
import { why } from "./data";

/** What the server writes down that somebody read: asked for once, when its place is opened, and again only when somebody presses for it. The last is what to show until it's here. */
export function useOnce<T>(of: string, read: () => Promise<T>): readonly [T | undefined, (now: T) => void, ReactNode] {
  const [value, set] = useState<T>();
  const [wrong, say] = useState("");
  const [turn, again] = useState(0);
  const latest = useRef(read);
  latest.current = read;
  useEffect(() => {
    let here = true;
    say("");
    latest.current().then(
      (v) => here && set(() => v),
      (e) => here && say(why(e)),
    );
    return () => void (here = false);
  }, [of, turn]);
  return [
    value,
    set,
    wrong ? (
      <p className="ns-comment" role="alert">
        {wrong}{" "}
        <button type="button" className="se-again" onClick={() => again(turn + 1)}>
          Try again
        </button>
      </p>
    ) : (
      <p className="ns-comment">Reading</p>
    ),
  ];
}
