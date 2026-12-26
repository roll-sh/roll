import { errorText, inWords } from "@/lib/error-text";
import { Unreachable } from "@/lib/roll-api";

/** A compute that didn't start: the server says so with all it logged. */
const SILENT = /^compute \S+ (exited|did not become ready):/;
/** Why something didn't work, as a sentence. */
export const why = (e: unknown) => {
  if (e instanceof Unreachable) return "Can't reach roll.";
  const said = inWords(errorText(e));
  if (SILENT.test(said)) return "Its compute didn't start.";
  return (/^roll /.test(said) ? said : said.charAt(0).toUpperCase() + said.slice(1)).replace(/([^.!?…:])$/, "$1.");
};
