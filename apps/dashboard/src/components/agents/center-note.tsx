import { HorizonMark } from "@roll/brand";
import { RotateCw } from "lucide-react";
import type { ReactNode } from "react";
import { TokenButton } from "../code/sign-in";
import { btn } from "../ui";

/** Connecting, or why it can't: the mark thinking (or still) over a line of text, and what to do about it. */
export function CenterNote({ children, shimmer = false, action }: { children: ReactNode; shimmer?: boolean; action?: ReactNode }) {
  return (
    <div className="fade-in grid h-full place-items-center px-6 text-center">
      <div className="flex flex-col items-center gap-4 text-fg">
        <HorizonMark size={40} state={shimmer ? "thinking" : "error"} label="" />
        <span className={`max-w-md text-[13px] ${shimmer ? "shimmer" : "text-muted"}`}>{children}</span>
        {action}
        {/* Without JavaScript (it never loaded, or never started) nothing replaces "Connecting…": a
            plain reload link shows after a while, by CSS alone. Running, the page says more by then. */}
        {shimmer && !action && (
          <a href="" className="late-hint text-[12.5px] text-subtle underline-offset-2 hover:text-fg hover:underline">
            Taking a while? Reload
          </a>
        )}
      </div>
    </div>
  );
}

/** What to do when loading failed or hangs: ask again, or paste another token (it may be stale, or another owner's). */
export function Trouble({ onRetry }: { onRetry: () => void }) {
  return (
    <div className="flex flex-wrap items-center justify-center gap-2">
      <button onClick={onRetry} className={btn}>
        <RotateCw className="size-3.5" />
        Retry
      </button>
      <TokenButton />
    </div>
  );
}
