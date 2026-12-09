/**
 * roll bots for the public roll.sh pages, read on the server: anonymously, so only public bots are
 * there. A signed-in viewer's browser reads again as them (`bots-data.ts`).
 */

import { createServerFn } from "@tanstack/react-start";
import { createBotsApi, type PublicBot } from "./bots-api";
import { readBot, readOwnerBots, type BotPage } from "./bots-read";
import { createCodeApi } from "./code-api";
import { serverApi } from "./roll-api";

export const loadOwnerBots = createServerFn({ method: "GET" })
  .validator((owner: string) => owner)
  .handler(({ data: owner }): Promise<PublicBot[] | null> => readOwnerBots(createBotsApi(serverApi()), owner));

export const loadBot = createServerFn({ method: "GET" })
  .validator((d: { owner: string; handle: string }) => d)
  .handler(({ data }): Promise<BotPage | null> => readBot(createBotsApi(serverApi()), createCodeApi(serverApi()), data.owner, data.handle, true));
