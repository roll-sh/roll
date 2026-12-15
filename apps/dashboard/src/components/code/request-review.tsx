import { UserPlus } from "lucide-react";
import { useEffect, useState } from "react";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { viewerBots } from "@/lib/bots-api";
import { codeApi, type Change } from "@/lib/code-api";
import { Picker, type PickerOption } from "../agents/ui/picker";
import { btn } from "../ui";

// Its own module: the picker (and the bots' faces) load with the pages writers work a pull request
// on, never with the page everyone reads.

/** Ask someone (or roll, or an app, or an agent) for a review. Writers only. */
export function RequestReview({ change, busy, run }: { change: Change; busy: string | null; run: (key: string, fn: () => Promise<unknown>) => Promise<unknown> }) {
  const [who, setWho] = useState<string | null>(null);
  const [required, setRequired] = useState(false);
  const reviewers = useReviewers(change.repo.split("/")[0]);
  const valid = /^(@[\w.-]+|agent:[\w.-]+|app:[\w.-]+|roll)$/.test(who?.trim() ?? "");
  return (
    <form
      className="space-y-2"
      onSubmit={async (e) => {
        e.preventDefault();
        if (!valid) return;
        const ok = await run("request-review", () => codeApi.requestReview(change.id, who!.trim(), required));
        if (ok !== undefined) setWho(null);
      }}
    >
      <div className="flex gap-2">
        <Picker label="Reviewer" value={who} onChange={setWho} options={reviewers} custom clearable placeholder="roll, an agent, an app or @name" searchPlaceholder="Search or type @name…" className="min-w-0 flex-1" />
        <button type="submit" disabled={!valid || busy !== null} className={btn} title="Request a review">
          <UserPlus className="size-3.5" />
        </button>
      </div>
      <label className="flex items-center gap-2 text-[11px] text-subtle">
        <input type="checkbox" checked={required} onChange={(e) => setRequired(e.target.checked)} className="accent-[var(--accent)]" />
        required — blocks landing until they review this head
      </label>
    </form>
  );
}

/**
 * Who a review can be asked of without typing: roll, the owner's bots, its other agents (its
 * `agent:` tokens) and its review apps. Only what the caller may list shows (a writer who doesn't manage the owner sees
 * roll and types the rest).
 */
function useReviewers(owner: string): PickerOption[] {
  const [rows, setRows] = useState<PickerOption[]>([{ id: "roll", label: "roll", hint: "roll's own review", icon: "agent" }]);
  useEffect(() => {
    let live = true;
    const roll: PickerOption = { id: "roll", label: "roll", hint: "roll's own review", icon: "agent" };
    Promise.allSettled([codeApi.tokens(owner), codeApi.reviewApps(owner), viewerBots.bots(owner)]).then(([tokens, apps, bots]) => {
      if (!live) return;
      // `agent:<handle>` naming one of the owner's bots asks the bot: it reads as a bot, face and all
      // (members list them; tokens only the owner's managers). A lead writes no code, so it reviews none.
      const allBots = (bots.status === "fulfilled" ? bots.value : null) ?? [];
      const isBot = new Set(allBots.map((b) => `agent:${b.handle}`));
      const asBots = allBots.filter((b) => !b.can_lead).map((b): PickerOption => ({ id: `agent:${b.handle}`, label: `@${b.handle}`, hint: "bot", icon: <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={16} />, group: "Bots" }));
      const agents = tokens.status === "fulfilled" ? tokens.value.filter((t) => t.name.startsWith("agent:") && !isBot.has(t.name)).map((t): PickerOption => ({ id: t.name, label: t.name.slice("agent:".length), hint: "agent", icon: "agent", group: "Agents" })) : [];
      const reviewApps = apps.status === "fulfilled" ? apps.value.map((a): PickerOption => ({ id: `app:${a.name}`, label: a.name, hint: "review app", icon: "workflow", group: "Review apps" })) : [];
      setRows([roll, ...asBots, ...agents, ...reviewApps]);
    });
    return () => {
      live = false;
    };
  }, [owner]);
  return rows;
}
