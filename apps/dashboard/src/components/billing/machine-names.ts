import { useEffect, useState } from "react";
import { sandboxesApi } from "@/lib/sandboxes-api";

/**
 * The names of the owner's machines on its bill: roll's machines run roll code's sandboxes, and a
 * statement's line names a machine by its id (`mch_…`, all billing's usage feed carries). A
 * sandbox it no longer has, or one another owner's project paid for, stays its id.
 */
export function useMachineNames(owner: string | null): Map<string, string> {
  const [names, setNames] = useState<Map<string, string>>(() => new Map());
  useEffect(() => {
    if (!owner) return;
    let live = true;
    sandboxesApi.list(owner).then(
      (l) => live && setNames(new Map(l.sandboxes.map((s) => [s.machine, s.name]))),
      // No names to show (sandboxes off, or none of the owner's): the ids stay.
      () => {},
    );
    return () => {
      live = false;
    };
  }, [owner]);
  return names;
}
