/**
 * Reading a bot's public pages, the same on the server (anonymously, `bots-server.ts`) and in the
 * browser (as the viewer, `bots-data.ts`): the bot, whether its owner is an organisation (its mark
 * in the header is a square), and its recent activity. A roll without bots, a bot that isn't there
 * and one the reader can't see are all `null`: a 404 to the page.
 */

import type { CodeApi } from "./code-api";
import { missing, type BotsApi, type PublicActivity, type PublicBot } from "./bots-api";
import { ApiError } from "./code-call";

export interface BotPage {
  bot: PublicBot;
  org: boolean;
  /** Newest first; null where the activity couldn't be read (the page still shows the bot). */
  activity: PublicActivity[] | null;
  /** Unix seconds, so the server and the browser say the same "3d ago". */
  now: number;
}

export async function readBot(bots: BotsApi, code: CodeApi, owner: string, handle: string, anonymous = false): Promise<BotPage | null> {
  let bot: PublicBot;
  try {
    bot = await bots.bot(owner, handle);
  } catch (e) {
    // Not there, or not for this reader: a 404. A viewer's 401 (a session that ended) is thrown, to be asked again as nobody.
    if (missing(e) || (e instanceof ApiError && (e.status === 403 || (anonymous && e.status === 401)))) return null;
    throw e;
  }
  const [activity, of] = await Promise.all([bots.activity(bot.owner, bot.handle).catch(() => null), code.owner(bot.owner).catch(() => null)]);
  return { bot, org: of?.kind === "org", activity, now: Date.now() / 1000 };
}

/** An owner's bots for their page's tab; null where this roll has no bots or they can't be read. */
export async function readOwnerBots(bots: BotsApi, owner: string): Promise<PublicBot[] | null> {
  try {
    return await bots.ownerBots(owner);
  } catch {
    // The tab is an extra on the owner's page: a failure never takes the page down.
    return null;
  }
}
