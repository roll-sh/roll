import type { Quote } from "./apps-api";
import { usd } from "./workspace-resources";

/**
 * What an app costs, said before it's made: at most that, at roll's sizes. The last part is the one that stays where
 * there's room for only one. `free`: its project's account is on Free, which is never charged (docs/billing.md).
 */
export function costSaid({ month, scales_to_zero }: Pick<Quote, "month" | "scales_to_zero">, free: boolean, apps = 1): { parts: string[]; more?: string } {
  const all = month.most * apps;
  const most = `at most ${usd(all < 10 ? all : Math.ceil(all)).replace(/(\d\d)\.00$/, "$1")} a month`;
  const parts = scales_to_zero ? ["$0 asleep", most] : [most];
  return free ? { parts: ["$0 on Free"], more: `Free is never charged. On a paid plan: ${parts.join(", ")}.` } : { parts };
}
