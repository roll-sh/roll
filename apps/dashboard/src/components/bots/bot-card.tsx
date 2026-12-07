import { Link } from "@/components/link";
import type { PublicBot } from "@/lib/bots-api";
import { botHref } from "@/lib/bots-api";
import { providerName } from "@/lib/bot-state";
import { LiveBotAvatar } from "./live-avatar";
import { BotChip } from "./bot-chip";
import { StateGlyph } from "./state-glyph";

/** The model a bot runs: `claude-opus-5-5`, or its provider's default. */
export const modelText = (b: Pick<PublicBot, "provider" | "model">) => b.model ?? `${providerName(b.provider)}, its default`;

/**
 * A bot in a list (an owner's Bots tab, docs/code/bots.md §10.2.1): its hexagon with the state
 * ring, its name with the "bot" chip, its handle, its role, what it's doing, who made it and its
 * model. The whole card opens its profile.
 */
export function BotCard({ bot: b }: { bot: PublicBot }) {
  return (
    <Link
      href={botHref(b.owner, b.handle)}
      className="group flex h-full flex-col rounded-xl border border-line bg-panel p-5 outline-none transition-[border-color,translate] duration-200 ease-out-soft hover:-translate-y-0.5 hover:border-line-2 focus-visible:ring-2 focus-visible:ring-accent/70 motion-reduce:transition-none motion-reduce:hover:translate-y-0"
    >
      <div className="flex items-start gap-3.5">
        <LiveBotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={40} state={b.display} />
        <div className="min-w-0 flex-1">
          <p className="flex min-w-0 items-center gap-2">
            <span className="truncate text-[14.5px] font-semibold tracking-[-0.02em]">{b.display_name}</span>
            <BotChip />
          </p>
          <p className="mt-0.5 truncate font-mono text-[12px] text-muted">@{b.handle}</p>
        </div>
        <StateGlyph state={b.display} className="mt-0.5 shrink-0 text-[12.5px]" />
      </div>
      <p className="mt-3.5 mb-4 line-clamp-2 min-h-[2.6em] text-[13px] leading-[1.3] text-fg/80">{b.role || <span className="text-subtle">No role yet.</span>}</p>
      <div className="mt-auto flex min-w-0 items-center justify-between gap-3 border-t border-line pt-3.5 text-[12px] text-muted">
        <span className="truncate">
          Made by <span className="text-fg/85">@{b.made_by}</span>
        </span>
        <span className={`max-w-[60%] shrink-0 truncate rounded-md border border-line px-1.5 py-0.5 text-muted ${b.model ? "font-mono text-[11px]" : "text-[11.5px]"}`} title={modelText(b)}>
          {modelText(b)}
        </span>
      </div>
    </Link>
  );
}
