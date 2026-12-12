import { Cpu, KeyRound, Network, Users } from "lucide-react";
import { HoverCard } from "@/components/hover";
import type { BotRequest, Home, TurnCredential } from "@/lib/bots-api";
import { article, decidedBy, homeText, keyName, providerName, runsOn } from "@/lib/bot-state";

const ICON = { pool: Users, owner_plan: Cpu, asker_plan: Cpu, endpoint: KeyRound, gateway: Network } as const;

/**
 * The "runs on" chip (docs/code/bots.md §10.2.6): which credential paid for a turn and where it
 * ran, and, in its hover card, which setting chose it and where that's changed. It never says which
 * pool account served a turn: roll doesn't know.
 */
export function RunsOn({
  credential,
  home,
  handle,
  org,
  requests,
  className = "",
}: {
  credential: TurnCredential | null;
  home: Home | null;
  handle: string;
  org: boolean;
  requests?: readonly BotRequest[];
  className?: string;
}) {
  const text = runsOn(credential, home);
  const chip = `relative inline-flex h-[22px] max-w-full min-w-0 items-center pointer-coarse:after:absolute pointer-coarse:after:-inset-y-2 pointer-coarse:after:inset-x-0 pointer-coarse:after:content-[''] gap-1.5 rounded-md border border-line px-1.5 text-[11.5px] text-muted transition-colors duration-150 hover:border-line-2 hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/70 ${className}`;
  if (!credential || !credential.mode) return <span className={chip}>{text}</span>;
  const Icon = ICON[credential.mode];
  const why = decidedBy(credential.decided_by, { handle, org, requests });
  return (
    <HoverCard
      width={300}
      tap
      className={chip}
      card={() => (
        <div className="space-y-3">
          <p className="flex items-start gap-2.5">
            <span className="mt-px grid size-7 shrink-0 place-items-center rounded-lg border border-line-2 bg-panel text-muted">
              <Icon className="size-3.5" />
            </span>
            <span className="min-w-0">
              <span className="block font-medium text-fg">{label(credential)}</span>
              {homeText(home) && <span className="block truncate text-[12.5px] text-muted">on {homeText(home)}</span>}
            </span>
          </p>
          <div className="border-t border-line pt-3">
            <p className="text-[12px] text-subtle">Why this one</p>
            <p className="mt-1 text-[13px] text-fg/90">{why.why}.</p>
            {why.where && <p className="mt-1.5 font-mono text-[11.5px] text-muted">{why.where}</p>}
          </div>
        </div>
      )}
    >
      <Icon aria-hidden className="size-3.5 shrink-0 text-subtle" />
      <span className="truncate">{text}</span>
    </HoverCard>
  );
}

/** What paid, as the card's title. */
function label(c: TurnCredential): string {
  switch (c.mode) {
    case null:
      return "Nothing set for unattended work";
    case "pool":
      return "The org's pool";
    case "gateway":
      return "Model gateway";
    case "owner_plan":
    case "asker_plan":
      return `${c.plan_of ? `@${c.plan_of}'s` : (article(providerName(c.provider)) === "an" ? "An" : "A")} ${providerName(c.provider)} plan`;
    case "endpoint":
      return `Key '${keyName(c)}'`;
  }
}
