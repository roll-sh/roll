import type { ComponentProps } from "react";
import { useTeamFace } from "@/lib/bots-team";
import { BotAvatar } from "./bot-avatar";

/**
 * A bot's head that lives as the sidebar's row does when the viewer works with the bot (`useTeamFace`):
 * working, reading, asking, asleep. Anyone else's bot keeps the state it was given.
 */
export function LiveBotAvatar(props: ComponentProps<typeof BotAvatar>) {
  const face = useTeamFace(props.owner, props.handle);
  if (!face || props.waiting) return <BotAvatar {...props} />;
  return <BotAvatar {...props} state={face.state ?? props.state} activity={face.activity} asleep={face.asleep || props.asleep} />;
}
