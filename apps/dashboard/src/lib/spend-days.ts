import type { SpendDays } from "./workspace-api";

/** The month's first day (unix day). Days and months are UTC, as billing counts them. */
const firstDay = (day: number) => day + 1 - new Date(day * 86_400_000).getUTCDate();
/** How many days an answer has: always all of the month so far. */
export const DAYS = 31;
/** Where this month begins in its days. */
export const monthIn = (s: Pick<SpendDays, "start">) => firstDay(s.start + DAYS - 1) - s.start;
