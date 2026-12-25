import type { ReactNode } from "react";
import { Power } from "lucide-react";
import { Button, Say } from "../states";
import { calledIn, useNosql } from "./data";

/** A place's own row of controls: the branch first, whatever it is. */
export const Bar = ({ children }: { children: ReactNode }) => <div className="ns-bar">{children}</div>;

/** What needs a branch that sleeps. It only wakes when somebody says so. */
export function Asleep({ children }: { children: string }) {
  const { db, all, doing, wake } = useNosql();
  const now = doing[db.id];
  const name = calledIn(all, db);
  return (
    <Say
      title={now?.failed ? `Couldn't wake ${name}` : `${name} is asleep`}
      action={
        <Button data-main disabled={!!now?.says} onClick={() => void wake(db)}>
          <Power />
          {now?.says ? "Waking" : now?.failed ? "Try again" : `Wake ${name}`}
        </Button>
      }
    >
      {now?.failed ?? children}
    </Say>
  );
}
