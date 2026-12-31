import type { ReactNode } from "react";
import type { Bot } from "../../bots";
import type { Behaviour } from "@/lib/bot-motion";
import { LiveBot } from "../../building/live-bot";

/** `open`: the bot is inside. `ask`: it waits in front for a yes. `shut`: no use waiting. */
export type Stand = "open" | "ask" | "shut";
const DOING: Record<Stand, Behaviour> = { open: "done", ask: "idle", shut: "asleep" };

/** A door with a room behind it, and the bot that wants in. `plate` is what's on the door itself. */
export function Door({ bot, stand, room, plate, asks }: { bot: Bot; stand: Stand; room?: ReactNode; plate?: ReactNode; asks?: ReactNode }) {
  return (
    <span aria-hidden className="pl-ac-door" data-stand={stand}>
      <span className="pl-ac-room">{room}</span>
      <span className="pl-ac-leaf"><i>{plate}</i><i /><b /></span>
      <span className="pl-ac-guest">
        {stand === "ask" && asks && <em>{asks}</em>}
        <LiveBot seed={bot.seed} color={bot.color} doing={DOING[stand]} look={stand !== "shut"} />
      </span>
    </span>
  );
}
