import { inOrder, useArranged } from "./arrange";
import { rosterOrder } from "./bot-together";
import { useInbox } from "./bots-inbox";
import { teamRows, useTeam, type TeamRow } from "./bots-team";
import { botOn, ownerOf, useDesk } from "./desks";
import { useOrgs, whoseBot, type Whose } from "./org-scope";
import { useViewer } from "./viewer";

/** What a bot has for the viewer: its question, and its replies they haven't read. The one number a row shows. */
export const rowWants = (r: TeamRow) => (r.chat?.unread ?? 0) + (r.kind === "asks" ? 1 : 0);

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

/** Every bot of the viewer's, whichever desk it's on, as they arrange themselves (`rosterOrder`). */
export function useRosterRows(): TeamRow[] {
  const viewer = useViewer();
  const team = useTeam();
  const inbox = useInbox(viewer.status === "signed_in");
  const rows = teamRows(team, inbox.items, Math.floor(Date.now() / 1000), undefined, viewer.status === "signed_in" && inbox.status === "ready" ? viewer.handle : null);
  const talked = settledTalk(rows);
  return rosterOrder(rows, (r) => ({ ...r.bot, talked: talked.get(r.bot.id) ?? 0 }));
}

/**
 * The desk's bots (`lib/desks.ts`) as the sidebar orders them: where they dragged each one (`list`
 * names the order, `arrange`), else `rosterOrder`. `read`: they are all here, or there are none to
 * have; null when they couldn't be read.
 */
export function useRoster(): { list: string; bots: TeamRow[]; placed: boolean; read: boolean | null } {
  const viewer = useViewer();
  const team = useTeam();
  const orgs = useOrgs();
  const desk = useDesk();
  const list = `bots:${desk.id}`;
  const placed = useArranged(list);
  const rows = useRosterRows().filter((r) => botOn(desk, r.bot, orgs));
  const read = viewer.status === "signed_in" ? (team.status === "error" ? null : team.status !== "idle" && team.status !== "loading") : viewer.status !== "checking";
  return { list, bots: inOrder(rows, placed, (r) => r.bot.id), placed: placed.length > 0, read };
}

/** Whose a bot is, by its owner's name, where that isn't the desk's own (`always`: there too). */
export function useWhoseBot(always = false): (owner: string) => Whose | null {
  const viewer = useViewer();
  const { orgs } = useOrgs();
  const desk = useDesk();
  const me = viewer.status === "signed_in" ? viewer.handle : null;
  return (owner) => whoseBot(owner, { orgs, scope: always ? null : ownerOf(desk, orgs) }, me);
}
