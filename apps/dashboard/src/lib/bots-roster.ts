import { inOrder, useArranged } from "./arrange";
import { rosterOrder } from "./bot-together";
import { useInbox } from "./bots-inbox";
import { teamRows, useTeam, type TeamRow } from "./bots-team";
import { useViewer } from "./viewer";

/** The list's name in what the viewer arranged (`arrange`). */
export const BOTS = "bots";

/**
 * When each bot was last talked with, as of when this set of bots first showed here: the order is
 * settled then, so a message or a bot starting work never moves a row out from under the pointer.
 */
let settled = { key: "", talked: new Map<string, number>() };
function settledTalk(rows: readonly TeamRow[]): ReadonlyMap<string, number> {
  const key = rows.map((r) => `${r.bot.id}:${r.bot.reports_to ?? ""}`).sort().join();
  if (key !== settled.key) settled = { key, talked: new Map(rows.map((r) => [r.bot.id, r.chat?.last?.at ?? 0])) };
  return settled.talked;
}

/** The viewer's bots as the sidebar orders them: where they dragged each one, else `rosterOrder`. `read`: they are all here, or there are none to have; null when they couldn't be read. */
export function useRoster(): { bots: TeamRow[]; placed: boolean; read: boolean | null } {
  const viewer = useViewer();
  const team = useTeam();
  const inbox = useInbox(viewer.status === "signed_in");
  const placed = useArranged(BOTS);
  const rows = teamRows(team, inbox.items, Math.floor(Date.now() / 1000), undefined, viewer.status === "signed_in" && inbox.status === "ready" ? viewer.handle : null);
  const talked = settledTalk(rows);
  const read = viewer.status === "signed_in" ? (team.status === "error" ? null : team.status !== "idle" && team.status !== "loading") : viewer.status !== "checking";
  return { bots: inOrder(rosterOrder(rows, (r) => ({ ...r.bot, talked: talked.get(r.bot.id) ?? 0 })), placed, (r) => r.bot.id), placed: placed.length > 0, read };
}
