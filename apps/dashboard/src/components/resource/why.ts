import { Unreachable } from "@/lib/roll-api";

/** A compute that didn't start: the server says so with all it logged. */
const SILENT = /^compute \S+ (exited|did not become ready):/;
/** Why something didn't work, as a sentence. */
export const why = (e: unknown) => {
  if (e instanceof Unreachable) return "Can't reach roll.";
  const said = (e instanceof Error ? e.message : String(e)).trim();
  if (SILENT.test(said)) return "Its compute didn't start.";
  return said.charAt(0).toUpperCase() + said.slice(1).replace(/([^.!?…:])$/, "$1.");
};
