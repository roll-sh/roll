/**
 * Where a bot's public pages get their data, as `packages-data.ts` does it: the server reads
 * anonymously (`bots-server.ts`), so a public bot's profile renders for everyone; a signed-in
 * viewer's browser asks as them, so a members-only bot is found by its members and stays a 404 for
 * everyone else. Loaders `await import()` this module.
 */

import { notFound, redirect } from "@tanstack/react-router";
import { botHref, viewerBots, type PublicBot } from "./bots-api";
import { readBot, readOwnerBots, type BotPage } from "./bots-read";
import { asSomeone, viewerCode } from "./repo-data";
import { ApiError } from "./code-call";

/** An owner's bots as this viewer reads them; null where this roll has no bots. */
export async function findOwnerBots(owner: string): Promise<PublicBot[] | null> {
  if (asSomeone()) {
    try {
      return await viewerBots.ownerBots(owner);
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 401)) return null;
    }
  }
  const { loadOwnerBots } = await import("./bots-server");
  return loadOwnerBots({ data: owner });
}

/**
 * A bot's profile, or the answer instead: a 404 (`notFound()`), or a 308 to the name it goes by
 * now (an owner renamed, a handle changed: the API answers the old one with the bot).
 */
export async function findBot(owner: string, handle: string, search = ""): Promise<BotPage> {
  let page: BotPage | null = null;
  let asked = false;
  if (asSomeone()) {
    try {
      page = await readBot(viewerBots, viewerCode(), owner, handle);
      asked = true;
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 401)) throw e;
    }
  }
  if (!asked) {
    const { loadBot } = await import("./bots-server");
    page = await loadBot({ data: { owner, handle } });
  }
  if (!page) throw notFound();
  const { bot } = page;
  if (bot.owner.toLowerCase() !== owner.toLowerCase() || bot.handle.toLowerCase() !== handle.toLowerCase())
    throw redirect({ href: `${botHref(bot.owner, bot.handle)}${search}`, statusCode: 308 });
  return page;
}
