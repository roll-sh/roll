import { useLayoutEffect, useRef, useState, type RefObject } from "react";
import { PromptWithFiles, type PlacedFile } from "./attachments";

/** Measure the longest unwrapped line in the actual prompt font, including file labels.
 * Keep enough room to type through the transition. Shrink a little later on the way
 * back so correcting a word near the boundary doesn't keep moving the controls. */
export function useLauncherWidth(
  bar: RefObject<HTMLDivElement | null>,
  field: RefObject<HTMLElement | null>,
  text: string,
  files: PlacedFile[],
  inline: boolean,
  singleLine: boolean,
) {
  const line = useRef<HTMLSpanElement>(null);
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const panel = bar.current;
    const input = field.current;
    const measure = line.current;
    if (!panel || !input || !measure) return;
    const fit = () => {
      const chrome = panel.offsetWidth - input.offsetWidth;
      const needed = measure.offsetWidth + chrome;
      const base = Math.min(720, Math.max(576, window.innerWidth * 0.86));
      setWidth((current) => {
        if (needed <= base - (current > 0 ? 104 : 48)) return 0;
        if (needed <= 840 - (current > 840 ? 104 : 48)) return 840;
        return 960;
      });
    };
    fit();
    const observer = new ResizeObserver(fit);
    observer.observe(measure);
    observer.observe(input);
    observer.observe(panel);
    return () => observer.disconnect();
  }, [bar, field, inline, singleLine]);
  return {
    width: width || "clamp(576px, 86vw, 720px)",
    measure: (
      <span aria-hidden inert className="invisible absolute size-0 overflow-clip">
        <span ref={line} className="block h-px w-max max-w-[960px] overflow-clip text-[16px] tracking-[-0.015em] whitespace-pre">
          <PromptWithFiles text={text} files={files} />
        </span>
      </span>
    ),
  };
}
