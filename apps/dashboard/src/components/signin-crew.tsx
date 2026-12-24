import type { MarkState } from "@roll/brand";
import type { ReactNode } from "react";
import type { Activity } from "@/lib/bot-activity";
import { CREW, CrewBot, CrewLand } from "./marketing/crew";

/** Where the sign-in is, as the crew sees it. */
export type CrewStep = "start" | "typing" | "busy" | "mail" | "check" | "problem" | "done";

const NOVA = 1;
/** Nova follows the sign-in; otherwise it's free, and watches the pointer. */
const NOVA_DOES: Partial<Record<CrewStep, Activity>> = { typing: "reading", mail: "searching" };

function doing(seat: number, step: CrewStep): Activity | null {
  if (step === "busy") return "writing";
  if (step === "done") return null;
  if (seat === NOVA) return NOVA_DOES[step] ?? null;
  return seat === 0 ? "reading" : "editing";
}

/**
 * The home page's bots at their laptops on the sign-in card's top edge, the hills behind them. Pip
 * and Kit get on with their work while Nova follows the sign-in; all three type while it's checked,
 * and look up once it's done. Decoration: the form says everything itself.
 *
 * `guest` takes Nova's seat (the consent screen's app, between the bots): on a short window it's the
 * only one left, so the card's buttons stay in view.
 */
export function SignInCrew({ step, state, guest }: { step: CrewStep; state: MarkState; guest?: ReactNode }) {
  return (
    <div aria-hidden className="sandbox-demo relative">
      <CrewLand state={state} className="-top-40" />
      <div className="flex justify-center gap-4 [clip-path:inset(-30%_-30%_0)] sm:gap-7">
        {CREW.map(({ name }, seat) => {
          if (guest && seat === NOVA)
            return (
              <div key={name} className="flex w-[5.75rem] items-end justify-center pb-3 sm:w-[6.5rem]">
                <div className="stage-bot">{guest}</div>
              </div>
            );
          const activity = doing(seat, step);
          return (
            <div key={name} className={`relative aspect-[100/88] w-[5.75rem] sm:w-[6.5rem] ${guest ? "[@media(max-height:760px)]:hidden" : ""}`}>
              <CrewBot seat={seat} delay={150 + seat * 140} state={activity ? "working" : seat === NOVA && step === "problem" ? "needs_you" : "done"} activity={activity} look />
            </div>
          );
        })}
      </div>
    </div>
  );
}
