import type { ReactNode } from "react";

// The colours things are told apart by (globals.css, "Identity"): none reads as a state.
const HUES = ["violet", "teal", "pink", "cyan", "purple", "slate", "green"];

/** A label's own colour, the same wherever it's named. */
export function labelColor(name: string): string {
  // What's broken is the one kind every repository names: always the rose.
  if (/^(kind\/|type:\s*)?bugs?$/i.test(name)) return "var(--id-rose)";
  let h = 2166136261;
  for (const c of name.toLowerCase()) h = Math.imul(h ^ c.codePointAt(0)!, 16777619);
  return `var(--id-${HUES[(h >>> 0) % HUES.length]})`;
}

export const labelLook = "inline-flex min-h-6 shrink-0 items-center gap-1.5 rounded-full border border-line-2 px-2 text-[12px] font-normal text-muted";

/** What a label shows: its dot and its name. */
export function LabelName({ name }: { name: string }): ReactNode {
  return (
    <>
      <span aria-hidden className="size-2 shrink-0 rounded-full" style={{ background: labelColor(name) }} />
      {name}
    </>
  );
}
