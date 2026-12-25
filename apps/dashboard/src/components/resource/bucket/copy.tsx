import type { ReactNode } from "react";
import { Check, Copy } from "lucide-react";
import { useCopied } from "../top-row";

/** Copies, and says so where it was pressed. */
export function CopyIt({ text, what, children }: { text: string; /** For whoever hears it: "its ID". */ what?: string; /** Its label; without one it's only the sign. */ children?: ReactNode }) {
  const says = what ? "Copy " + what : "Copy";
  const [copied, copy] = useCopied();
  return (
    <button type="button" className={children ? "rp-button" : "rp-place bu-copy"} title={children ? undefined : "Copy"} aria-label={copied ? "Copied" : children ? undefined : says} onClick={() => copy(text)}>
      {copied ? <Check /> : <Copy />}
      {children && (copied ? "Copied" : children)}
    </button>
  );
}
