import type { ReactNode } from "react";
import { Check, CircleAlert, CircleDashed, LoaderCircle } from "lucide-react";
import { Exact } from "./exact";

export const text = "min-h-6 rounded text-[12.5px] font-medium text-accent hover:underline";
export const quiet = "h-8 rounded-md px-3 text-[12.5px] text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-50";
export const main = "h-8 rounded-md bg-fg px-3 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-50";

/** `why` beside "made": it's still there, because it couldn't be taken back. "waits": it isn't there, and nothing failed. */
export type Went = { at: "going" | "made" | "sent" | "failed" | "waits"; why?: string; /** The exact answer, where `why` isn't it. */ exact?: string };

export function toggled(all: ReadonlySet<string>, id: string, on: boolean) {
  const next = new Set(all);
  if (on) next.delete(id);
  else next.add(id);
  return next;
}

/** One app, or Secrets: ticked before, and how it went after. */
export function Item({ mark, name, how, there, ticked, fixed, tick, says, under }: { mark: ReactNode; name: string; how?: Went; there: boolean; ticked: boolean; fixed: boolean; tick: (on: boolean) => void; says?: ReactNode; /** Below its name. */ under?: ReactNode }) {
  return (
    <li className="py-2">
      <div className="flex min-h-6 items-center gap-2.5">
        <label className={`flex min-w-0 items-center gap-2.5 ${says ? "max-w-[60%] shrink-0" : ""}`}>
          <span className="grid size-4 shrink-0 place-items-center">
            {how?.at === "going" ? (
              <LoaderCircle className="size-3.5 animate-spin text-muted motion-reduce:animate-none" />
            ) : how?.at === "failed" ? (
              <CircleAlert className="size-4 text-danger" strokeWidth={1.5} />
            ) : how?.at === "waits" ? (
              <CircleDashed className="size-4 text-subtle" strokeWidth={1.5} />
            ) : how || there ? (
              <Check aria-label="It's there" className="size-4 text-muted" strokeWidth={1.75} />
            ) : (
              <input type="checkbox" className="size-3.5 accent-[var(--accent)]" checked={ticked} disabled={fixed} onChange={(e) => tick(e.target.checked)} />
            )}
          </span>
          <span aria-hidden className="contents">
            {mark}
          </span>
          <span className={`min-w-0 truncate font-medium ${fixed && !how && !there ? "text-muted" : ""}`}>{name}</span>
        </label>
        {says && <span className="ml-auto min-w-0 text-right text-[12.5px] text-muted">{says}</span>}
      </div>
      {under}
      {how?.why && (
        <div role="alert" className="mt-1 pl-[56px] text-[12.5px] text-danger">
          {how.why}
          <Exact key={how.exact} text={how.exact} />
        </div>
      )}
    </li>
  );
}
