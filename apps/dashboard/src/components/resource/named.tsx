import { createContext, useContext, useState, type CSSProperties, type ReactNode, type UIEvent } from "react";
import { createPortal } from "react-dom";
import { ArrowLeft } from "lucide-react";
import { usePageAddress } from "./address";
import type { Place } from "./page";

type Line = { place: Place; called: HTMLElement | null; tools: HTMLElement | null };
/** The line over a place that no tab names. Null in the others. */
const Line = createContext<Line | null>(null);

/** What's scrolled under the line gets an edge there: whatever scrolls and starts right below it. */
const edge = ({ currentTarget: at, target: el }: UIEvent<HTMLElement>) => {
  if (el instanceof Element && at.contains(el) && Math.abs(el.getBoundingClientRect().top - at.firstElementChild!.getBoundingClientRect().bottom) < 2) at.toggleAttribute("data-under", el.scrollTop > 0);
};

/** Where a place stands. One under "…" has its name over it: no tab is marked there. */
export function PlaceBody({ place, children }: { place?: Place; children: ReactNode }) {
  const { asked } = usePageAddress();
  const [called, setCalled] = useState<HTMLElement | null>(null);
  const [tools, setTools] = useState<HTMLElement | null>(null);
  const body = (
    <div className="rp-body" data-place={place?.id} role="group" aria-label={place?.name}>
      {children}
    </div>
  );
  if (!place?.more || place.titled === true || (place.titled === "item" && asked.item)) return body;
  return (
    <div className="rp-at" data-column={place.column ? "" : undefined} style={place.column ? ({ "--column": `${place.column}px` } as CSSProperties) : undefined} onScrollCapture={edge}>
      <header className="rp-line">
        <div>
          {/* A place that's hidden keeps them: they're the same when it's back. */}
          <div className="rp-called" ref={(el) => void (el && setCalled(el))}>
            <h1>{place.name}</h1>
          </div>
          <div className="rp-tools" ref={(el) => void (el && setTools(el))} />
        </div>
      </header>
      <Line value={{ place, called, tools }}>{body}</Line>
    </div>
  );
}

/**
 * A place's own buttons and its Find, at the end of the line with its name. `of` is what the place is of,
 * beside the name: a branch, an environment. In a place with a tab they stand where they're written.
 */
export function PlaceTools({ of, children }: { of?: ReactNode; children?: ReactNode }) {
  const line = useContext(Line);
  if (!line)
    return (
      <div className="rp-line">
        <div>
          <div className="rp-called">{of}</div>
          <div className="rp-tools">{children}</div>
        </div>
      </div>
    );
  return (
    <>
      {of && line.called && createPortal(<div className="rp-of">{of}</div>, line.called)}
      {children && line.tools && createPortal(children, line.tools)}
    </>
  );
}

/** One thing opened in a place: its name takes the place's, which becomes the way back. */
export function PlaceTitle({ children, back, through = [] }: { /** Its name, with its mark before it. */ children: ReactNode; /** Instead of closing `item`. */ back?: () => void; /** What stands between the two. */ through?: readonly { name: string; run: () => void }[] }) {
  const line = useContext(Line);
  const { go } = usePageAddress();
  if (!line) return <h1 className="rp-item">{children}</h1>;
  const ways = [{ name: line.place.name, run: back ?? (() => go({ item: null })) }, ...through];
  return (
    line.called &&
    createPortal(
      <div className="rp-item">
        {ways.map((w) => (
          <button key={w.name} type="button" onClick={w.run}>
            <ArrowLeft />
            <span>{w.name}</span>
          </button>
        ))}
        <h1>{children}</h1>
      </div>,
      line.called,
    )
  );
}
