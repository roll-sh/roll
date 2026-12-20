/**
 * The word "bot" beside a bot's name, as a hairline chip (docs/code/bots.md §10.1): in every
 * byline, picker, card and profile, so the hexagon is never the only thing that says it isn't a
 * person.
 */
export function BotChip({ className = "" }: { className?: string }) {
  return (
    <span
      className={`inline-flex h-[17px] shrink-0 items-center rounded-[5px] border border-line-2 px-[5px] text-[10.5px] leading-none font-medium tracking-[0.01em] text-muted select-none ${className}`}
    >
      bot
    </span>
  );
}

/**
 * A person's own bot outside their own space (docs/code/bots.md §4.7), as everyone there sees it:
 * "@ana's bot" with the chip, never its handle or face, and nothing to open.
 */
export function ViaBot({ via, className = "" }: { via: string; className?: string }) {
  return (
    <span className={`inline-flex min-w-0 items-center gap-1.5 ${className}`}>
      <span className="truncate font-medium text-fg">@{via}&rsquo;s bot</span>
      <BotChip />
    </span>
  );
}
