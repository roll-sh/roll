import { Plus } from "lucide-react";
import { useLayoutEffect, useRef, type CSSProperties, type ReactNode, type RefObject } from "react";
import type { Adding } from ".";
import "./add.css";

/** What was typed or pasted before the panel's code was here. */
export type Early = { text: string; pasted?: string; /** It stood here already: the panel takes its place without arriving again. */ shown?: boolean };

/** What the box says it takes. `links`: something can be made of an address here. */
export const boxSays = (from: { kind: string; name: string } | undefined, links: boolean) => (from ? (from.kind === "repo" ? `Deploy ${from.name}` : `Connect ${from.name} to…`) : links ? "Paste a link, or type what you need" : "Type what you need");
/** A box takes the focus as it opens, except where that would bring up a phone's keyboard. */
export const takeFocus = (box: HTMLElement | null) => matchMedia("(pointer: fine)").matches && box?.focus({ preventScroll: true });
export const placeStyle = (adding: Partial<Adding>) => adding.screen && ({ "--x": adding.screen.x + "px", "--y": adding.screen.y + "px" } as CSSProperties);

/** The Add panel's box, there from the first press: what's typed while the rest arrives is kept for it. */
export function AddComing({ adding, above, from, links, early, close }: { adding: Partial<Adding>; /** What stands over an empty project's own. */ above?: ReactNode; from?: { kind: string; name: string }; links: boolean; early: RefObject<Early>; close: () => void }) {
  const box = useRef<HTMLInputElement>(null);
  const inline = adding.place === "inline";
  useLayoutEffect(() => {
    early.current.shown = true;
    takeFocus(box.current);
  }, [early]);
  return (
    <>
      {!inline && <div className="ad-back" data-dim={adding.place === "middle" || undefined} onPointerDown={close} />}
      <div className={inline ? "ad-start" : "ad-place"} data-place={adding.place} style={placeStyle(adding)}>
        {inline && above}
        <div
          className={`ad-field ${inline ? "ad-inline" : "pop"}`}
          role={inline ? undefined : "dialog"}
          aria-label={inline ? undefined : "Add"}
          aria-busy="true"
          onKeyDown={(e) => {
            e.stopPropagation();
            if (e.key === "Escape") close();
          }}
        >
          <div className="ad-top">
            <Plus size={18} strokeWidth={1.75} />
            <input
              ref={box}
              aria-label="Add"
              placeholder={adding.scope ? "" : boxSays(from, links)}
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => void (early.current.text = e.target.value)}
              // Kept whole (a box drops its lines) and not shown: it can be a .env.
              onPaste={(e) => {
                const words = e.clipboardData.getData("text");
                if (!words.trim() || (e.currentTarget.value && !words.includes("\n"))) return;
                e.preventDefault();
                early.current.pasted = words;
              }}
            />
          </div>
          <div className="ad-list skeleton-in">
            <div className="ad-wait" />
            <div className="ad-wait" />
          </div>
        </div>
      </div>
    </>
  );
}
