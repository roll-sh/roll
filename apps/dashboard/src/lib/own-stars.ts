/**
 * roll's own repository, on roll and on GitHub, and its stars on each for the marketing header.
 * Small: it's in every page's entry.
 */
export const GITHUB_REPO = "roll-sh/roll";
export const ROLL_REPO = "roll/roll";

/** How many starred it in each place; null where it isn't known. */
export type OwnStars = { roll: number | null; github: number | null };

let known: Promise<OwnStars> | undefined;

/**
 * roll's stars, for a marketing page's loader. Never throws, so a page never fails over them. A
 * browser asks once and keeps the answer.
 */
export function ownStars(): Promise<OwnStars> {
  const read = () => import("./own-stars-server").then((m) => m.loadOwnStars());
  const unknown = (): OwnStars => {
    known = undefined;
    return { roll: null, github: null };
  };
  if (typeof window === "undefined") return read().catch(unknown);
  return (known ??= read().catch(unknown));
}
