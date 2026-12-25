import { Power } from "lucide-react";
import { Button, Say } from "../states";
import { calledIn, useSearch } from "./data";

/** What needs a branch that sleeps. It only wakes when somebody says so, and not at all past its limit. */
export function Asleep({ children }: { children: string }) {
  const { cluster: c, all, doing, wake } = useSearch();
  const now = doing[c.id];
  const name = calledIn(all, c);
  if (c.spend_capped_at) return <Say title={`${name} is stopped`}>It reached what it may cost this month. Nothing in it is lost.</Say>;
  return (
    <Say
      title={now?.failed ? `Couldn't wake ${name}` : `${name} is asleep`}
      action={
        <Button data-main disabled={!!now?.says} onClick={() => void wake(c)}>
          <Power />
          {now?.says ? "Waking" : now?.failed ? "Try again" : `Wake ${name}`}
        </Button>
      }
    >
      {now?.failed ?? children}
    </Say>
  );
}
