import { ChevronRight } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import "./exact.css";

/** The server's exact words under what the page says itself. They're for whoever looks into it, so they wait to be asked for, as in Secrets. */
export function Exact({ text }: { text?: string }) {
  const [open, set] = useState(false);
  const its = useRef<HTMLElement>(null);
  // At the foot of a list it would open out of sight.
  useEffect(() => void (open && its.current?.scrollIntoView({ block: "nearest" })), [open]);
  if (!text) return null;
  return (
    <div className="exact">
      <button type="button" aria-expanded={open} onClick={() => set(!open)}>
        The exact error
        <ChevronRight aria-hidden="true" />
      </button>
      {open && <code ref={its}>{text}</code>}
    </div>
  );
}
