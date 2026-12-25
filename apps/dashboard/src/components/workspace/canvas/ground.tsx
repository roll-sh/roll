import { useEffect, useRef, type RefObject } from "react";
import { BoardField } from "../board-field";

/** The canvas's moving ground: the dots answer the pointer, a click, a card arriving and work under way. */
export function Ground({
  stage,
  field,
  ready,
  busy,
  reduce,
}: {
  stage: RefObject<HTMLDivElement | null>;
  field: RefObject<BoardField | null>;
  ready: () => void;
  busy: boolean;
  reduce: boolean;
}) {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const made = new BoardField(canvas.current!, stage.current!);
    field.current = made;
    ready();
    const refresh = () => made.refreshColors();
    const scheme = matchMedia("(prefers-color-scheme: light)");
    scheme.addEventListener("change", refresh);
    const theme = new MutationObserver(refresh);
    theme.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme", "class"] });
    return () => {
      scheme.removeEventListener("change", refresh);
      theme.disconnect();
      made.destroy();
      field.current = null;
    };
  }, [stage, field, ready]);
  useEffect(() => field.current?.setReducedMotion(reduce), [field, reduce]);
  useEffect(() => field.current?.setScene({ boxes: new Map(), edges: [], busy }), [field, busy]);
  return <canvas ref={canvas} className="pc-ground" aria-hidden="true" />;
}
