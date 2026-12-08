import { useEffect, useState } from "react";
import { viewerBots, type BotOptions, type OwnerBotSettings, type Pool } from "@/lib/bots-api";
import { decideCredential, type BotForCredential, type Decision } from "@/lib/bot-credential";
import { credentialContext } from "./credential-picker";

/**
 * What an owner's settings say for its bots, read once per owner per page and shared: its
 * settings, its pool, and what its bots may choose from. The list's and the bot page's "runs on"
 * chips are decided from it before a bot has run (§3.4); a read that fails leaves it null and the
 * chip says only the bot's own setting.
 */
export interface OwnerContext {
  owner: string;
  org: boolean;
  settings: OwnerBotSettings;
  pool: Pool | null;
  options: BotOptions | null;
}

const cache = new Map<string, Promise<OwnerContext | null>>();

export function readOwnerContext(owner: string, org: boolean, fresh = false): Promise<OwnerContext | null> {
  const k = `${owner.toLowerCase()}:${org}`;
  if (fresh) cache.delete(k);
  let p = cache.get(k);
  if (!p) {
    p = Promise.all([viewerBots.settings(owner), org ? viewerBots.pool(owner).catch(() => null) : Promise.resolve(null), viewerBots.options(owner).catch(() => null)]).then(
      ([settings, pool, options]) => ({ owner, org, settings, pool, options }),
      () => {
        cache.delete(k);
        return null;
      },
    );
    cache.set(k, p);
  }
  return p;
}

export function useOwnerContext(owner: string | null, org: boolean, version = 0): OwnerContext | null {
  const [ctx, setCtx] = useState<OwnerContext | null>(null);
  useEffect(() => {
    setCtx(null);
    if (!owner) return;
    let on = true;
    void readOwnerContext(owner, org, version > 0).then((c) => on && setCtx(c));
    return () => {
      on = false;
    };
  }, [owner, org, version]);
  return ctx;
}

/** What a turn this viewer asks for would run on now. */
export function predict(bot: BotForCredential, ctx: OwnerContext | null, viewer: string | null): Decision | null {
  if (!ctx) return null;
  return decideCredential(bot, credentialContext(ctx), { asker: viewer, askerHasPlan: true });
}
