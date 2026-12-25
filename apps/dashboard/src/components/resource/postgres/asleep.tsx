import { useEffect, type ReactNode } from "react";
import { Power } from "lucide-react";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Button, Say } from "../states";
import { useDb } from "./data";

/** What needs a compute that sleeps. It only wakes when somebody says so. */
export function Asleep({ children }: { children: string }) {
  const { branch, doing, wake, again } = useDb();
  const { can } = useOpenCard();
  const now = doing[branch.id];
  // Somebody else woke it, or a connection did: that takes a second.
  const starts = branch.endpoint?.state === "starting";
  useEffect(() => {
    if (!starts) return;
    const id = setInterval(() => void again(), 800);
    return () => clearInterval(id);
  }, [starts, again]);
  return (
    <Say
      title={now?.failed ? `Couldn't wake ${branch.name}` : `${branch.name} is asleep`}
      action={
        can.change && <Button data-main disabled={!!now?.says || starts} onClick={() => void wake(branch)}>
          <Power />
          {now?.says || starts ? "Waking" : now?.failed ? "Try again" : `Wake ${branch.name}`}
        </Button>
      }
    >
      {now?.failed ?? children}
      {!can.change && <> Only admins wake it. <AskAdmins /></>}
    </Say>
  );
}

/** A place's own row of controls: the branch first, whatever it is. */
export const Bar = ({ children }: { children: ReactNode }) => <div className="pg-bar">{children}</div>;
