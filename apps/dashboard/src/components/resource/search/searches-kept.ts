import { formatCount } from "@/lib/format-count";
import type { JudgmentList } from "@/lib/search-evaluate";

const some = (n: number, one: string, many = `${one}s`) => `${formatCount(n)} ${n === 1 ? one : many}`;
const listed = (all: readonly string[]) => (all.length < 2 ? all.join("") : `${all.slice(0, -1).join(", ")} and ${all.at(-1)}`);

/** What was made from an index's searches. A part that couldn't be read is left out, and is named without its size. */
export type MadeOfThem = { searches?: number; suggestions?: readonly { index: string; docs: number | null }[]; lists?: readonly JudgmentList[] };

/** roll builds an index's suggestions into `<index>-suggestions-<ms>`, which apps ask for without the end. */
export const suggestionsOf = <T extends { index: string }>(all: readonly T[], names: readonly string[]) => all.filter((i) => names.includes(/^(.+)-suggestions-\d{13}$/.exec(i.index)?.[1] ?? ""));
/** The rating lists that were made from what people clicked in it. Those somebody wrote or brought stay. */
export const listsOf = (all: readonly JudgmentList[], names: readonly string[]) => all.filter((l) => l.source === "clicks" && names.includes(l.clicks?.index ?? ""));

/** All that's deleted with the searches when an index stops keeping them, which nothing brings back. */
export function lostWith({ searches, suggestions, lists }: MadeOfThem): string {
  const built = suggestions?.map((s) => s.index.replace(/-\d+$/, ""));
  const goes = [
    searches === undefined ? "What was kept until now" : searches && `${some(searches, "search", "searches")} of the last 30 days`,
    built ? built.length && `the suggestions made from them (${suggestions!.map((s, i) => `${built[i]}${s.docs === null ? "" : `, ${formatCount(s.docs)}`}`).join("; ")})` : "the suggestions made from them",
    lists ? lists.length && `the rating ${lists.length === 1 ? "list" : "lists"} made from clicks (${lists.map((l) => `${l.name}${l.ratings === undefined ? "" : `, ${some(l.ratings, "rating")}`}`).join("; ")})` : "the rating lists made from clicks",
  ].filter((t): t is string => !!t);
  if (!goes.length) return "Nothing was kept in the last 30 days.";
  const apps = built?.length ? ` Apps that ask for ${listed(built)} get an error from then on.` : "";
  return `This is deleted: ${listed(goes).replace(/^What/, "what")}.${apps} It can't be undone.`;
}
