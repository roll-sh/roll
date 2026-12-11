import { Plus } from "lucide-react";
import { Link } from "@/components/link";
import { EmptyPanel, primary } from "@/components/ui";
import type { PublicBot } from "@/lib/bots-api";
import { BotAvatar } from "./bot-avatar";
import { BotCard } from "./bot-card";

const NEW_BOT = "/dashboard/bots/new";

/**
 * An owner's Bots tab (`/<owner>?tab=bots`, docs/code/bots.md §10.2.1): the teammates it made, in
 * cards, then its members' own bots. Everyone sees the public ones, members the members-only ones
 * too. Managers get New bot, and the place to make the first one.
 */
export function OwnerBotsTab({ owner, bots, manager }: { owner: string; bots: PublicBot[]; manager: boolean }) {
  const byName = (a: PublicBot, b: PublicBot) => a.display_name.localeCompare(b.display_name, "en", { sensitivity: "base" });
  const team = bots.filter((b) => !b.personal).sort(byName);
  const own = bots.filter((b) => b.personal).sort(byName);
  // Working, not merely open: a bot on hold or waiting on someone isn't working now.
  const busy = bots.filter((b) => b.display === "thinking" || b.display === "working").length;
  if (bots.length === 0)
    return manager ? (
      <EmptyPanel>
        <span className="flex items-center gap-2" aria-hidden>
          {["rev", "fixer", "docs"].map((h, i) => (
            <span key={h} className={i === 1 ? "" : "opacity-60"}>
              <BotAvatar owner={owner} handle={h} size={i === 1 ? 40 : 32} />
            </span>
          ))}
        </span>
        <h2 className="mt-1 text-[15px] font-medium">No bots yet</h2>
        <p className="max-w-md text-[13px] text-muted">
          A bot is a teammate that writes code, reviews pull requests and fixes failing checks. Mention it in a pull request or an issue, or hand it an issue, and it
          works on its own branch.
        </p>
        <Link href={NEW_BOT} className={primary}>
          <Plus className="size-3.5" /> Make one
        </Link>
      </EmptyPanel>
    ) : null;
  return (
    <div className="rise">
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div className="min-w-0">
          <h2 className="text-[15px] font-semibold tracking-[-0.02em]">Bots</h2>
          <p className="mt-1 text-[13px] text-muted">
            Mention one in a pull request or an issue to hand it the work.
            {busy > 0 && (
              <>
                {" "}
                <span className="text-fg/85">{busy} working now.</span>
              </>
            )}
          </p>
        </div>
        {manager && (
          <Link href={NEW_BOT} className={primary}>
            <Plus className="size-3.5" /> New bot
          </Link>
        )}
      </div>
      {team.length > 0 && <Grid bots={team} />}
      {own.length > 0 && (
        <section className="mt-10" aria-labelledby="own-bots">
          <h3 id="own-bots" className="text-[13px] font-semibold">
            Members&apos; own bots
          </h3>
          <p className="mt-1 text-[12.5px] text-muted">Made by a member for themselves; they work in this owner&apos;s repos.</p>
          <Grid bots={own} />
        </section>
      )}
    </div>
  );
}

function Grid({ bots }: { bots: PublicBot[] }) {
  return (
    <ul className="mt-5 grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
      {bots.map((b) => (
        <li key={`${b.owner}/${b.handle}`}>
          <BotCard bot={b} />
        </li>
      ))}
    </ul>
  );
}
