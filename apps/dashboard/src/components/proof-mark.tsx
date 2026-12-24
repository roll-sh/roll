import { Check } from "lucide-react";
import type { ReactNode } from "react";
import { PersonAvatar } from "./workspace/account";

/**
 * "Confirm it's you" as a picture: the person, what vouches for them, and the dots between. The
 * dots run while roll waits for an answer, and meet in a check once it has one.
 */
export function ProofMark({ name, by, state }: { name: string; by: ReactNode; state: "still" | "waiting" | "done" }) {
  return (
    <div aria-hidden className="proof-mark flex items-center justify-center" data-state={state}>
      <PersonAvatar name={name} size={56} />
      <span className="relative flex w-24 items-center justify-center gap-[9px]">
        {[0, 1, 2, 3, 4].map((i) => (
          <i key={i} style={{ animationDelay: `${i * 130}ms` }} />
        ))}
        <b className="absolute grid size-7 place-items-center rounded-full bg-fg text-bg">
          <Check className="size-4" strokeWidth={2.25} />
        </b>
      </span>
      <span key={state === "done" ? "done" : "by"} className="grid size-14 shrink-0 place-items-center rounded-full border border-line-2 bg-panel-2 text-fg [&_svg]:size-6">
        {by}
      </span>
    </div>
  );
}
