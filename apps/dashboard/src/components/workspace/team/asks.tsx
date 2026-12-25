import { ChevronRight } from "lucide-react";
import { Portrait } from "@/components/repo/avatar";
import { approvalsNeeded } from "@/lib/workspace-elevation";
import { openTeam } from "./open";
import { lent, LONG, roleIn, useMyId, type Ask } from "./role";
import { whenOf } from "./when";

/** Who asked for a role for a while, or has one, each leading to its answer. */
export function Asks({ asks, called }: { asks: readonly Ask[]; called: (slug: string) => string }) {
  const me = useMyId();
  return asks.map((a) => {
    const mine = a.user === me;
    const left = approvalsNeeded(a);
    const what = roleIn(a, called);
    return (
      <button key={a.id} type="button" className="tw-asks" onClick={() => openTeam({ what: "ask", id: a.id })}>
        <Portrait name={a.handle} size={28} />
        <span>
          <strong>{lent(a) ? `${mine ? "You're" : `${a.handle} is`} ${what}` : a.state === "unconfirmed" ? `${a.via ?? "A token"} asks for you to be ${what}` : `${mine ? "You asked" : `${a.handle} asks`} to be ${what}`}</strong>
          <small>{lent(a) ? `Until ${whenOf(a.until!)}` : a.state === "unconfirmed" ? "Nobody sees it until you confirm it" : [`For ${LONG[a.for]}`, mine ? `${left} more ${left === 1 ? "yes" : "yeses"} to go` : a.approved_by.includes(me!) ? "You said yes" : a.reason].join(" · ")}</small>
        </span>
        <ChevronRight size={14} strokeWidth={1.5} />
      </button>
    );
  });
}
