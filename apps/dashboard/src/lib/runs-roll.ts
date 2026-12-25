import { useSession } from "./accounts-session";
import { useOperatorToken } from "./code-token";

/**
 * Whether who's here runs this roll: one of its admins, whoever holds the operator's token, or anybody
 * on a roll without accounts. `undefined` until it's known. The server decides; this only keeps people
 * from what it would refuse.
 */
export function useRunsRoll(): boolean | undefined {
  const session = useSession();
  const operator = useOperatorToken();
  if (operator) return true;
  if (session.status === "loading") return undefined;
  return session.status !== "signed_in" || !!session.user.admin;
}
