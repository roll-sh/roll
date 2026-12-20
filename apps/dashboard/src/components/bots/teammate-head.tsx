import { teamBot, useTeam } from "@/lib/bots-team";
import { BotAvatar } from "./bot-avatar";

/** Another bot of the owner, as small as a line needs it: its living head when the viewer works with it. */
export function TeammateHead({ owner, handle, size = 18, going = false }: { owner: string; handle: string; size?: number; going?: boolean }) {
  const team = useTeam();
  const b = teamBot(team, owner, handle);
  return <BotAvatar owner={owner} handle={handle} avatar={b?.avatar} size={size} state={going ? "thinking" : undefined} />;
}
