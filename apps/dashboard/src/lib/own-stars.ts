/** roll's own repository, on roll and on GitHub, whose stars the marketing header shows. */
export const GITHUB_REPO = "roll-sh/roll";
export const ROLL_REPO = "roll/roll";

/** How many starred it in each place; null where it isn't known. */
export type OwnStars = { roll: number | null; github: number | null };
