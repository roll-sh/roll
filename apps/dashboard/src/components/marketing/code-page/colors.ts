import type { CSSProperties } from "react";
import type { BotColor } from "@/lib/bot-color";
import { fillOf, HUE, inkOf, oklch } from "../building/palette";
import { onSchemeChange } from "../in-view";

/** What the page's canvases draw with: a bot's hue is the building's palette, and everything else the page's own tokens. */
export { fillOf, inkOf };
export const SANS = '"Geist Variable", system-ui, sans-serif';
export const MONO = '"Geist Mono Variable", ui-monospace, monospace';

/** The page's tokens as they are now (code-page.css, globals.css). */
export const tones = {
  bg: "#000000",
  fg: "#ededed",
  muted: "#959595",
  danger: "#ff3b30",
  word: "#0e0e0e",
  change: "#1a1a1a",
  edge: "#2e2e2e",
  line: "#3a3a3a",
  /** Merges in a heap, and the layers of main. */
  specks: ["#262626", "#333333", "#444444", "#5a5a5a"],
};
/** Reads the tokens off `el`, now and whenever the theme changes. Answers what stops it. */
export function tune(el: Element, changed: () => void): () => void {
  const read = () => {
    const css = getComputedStyle(el);
    const of = (name: string, was: string) => css.getPropertyValue(name).trim() || was;
    for (const k of ["bg", "fg", "muted", "danger"] as const) tones[k] = of(`--${k}`, tones[k]);
    for (const k of ["word", "change", "edge", "line"] as const) tones[k] = of(`--cd-${k}`, tones[k]);
    tones.specks = tones.specks.map((was, i) => of(`--cd-speck-${i + 1}`, was));
  };
  read();
  return onSchemeChange(() => {
    read();
    changed();
  });
}

export const handOf = (color: BotColor) => oklch(HUE[color][0] - 0.13, HUE[color][1] * 0.85, HUE[color][2]);
/** Whose it is, as the thin edge of a line: a bot's colour, or a quiet grey for a person. */
export const edgeOf = (color: BotColor | null) => ({ "--c": color ? fillOf(color) : "var(--subtle)" }) as CSSProperties;
