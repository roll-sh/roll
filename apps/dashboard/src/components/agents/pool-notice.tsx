/**
 * The pool's notice (docs/code/bots.md §6.3, "Machines on the pool"), like `GatewayNotice`:
 * everywhere a machine uses the org's pool, roll says that its Claude Code and Codex requests run
 * on the accounts the org's members added to it and go out from the pool's machine. The words are
 * `poolNoticeText` (`lib/agents-access.ts`), written once.
 *
 * - `panel`: the connect popover, a machine's `roll-pool` endpoint in its settings;
 * - `inline`: on the pool's card, under the machines that use it.
 */

import { UsersRound } from "lucide-react";
import { poolNoticeText } from "@/lib/agents-access";
import { cn } from "./ui";

export function PoolNotice({
  host,
  who,
  sandbox,
  variant = "panel",
  className,
}: {
  /** The pool's machine, when it's known here. */
  host: string | null;
  who: "this" | readonly string[];
  /** The pool runs on a sandbox (it wakes for the requests); `null` when it isn't known here. */
  sandbox: boolean | null;
  variant?: "panel" | "inline";
  className?: string;
}) {
  const text = poolNoticeText(host, who, sandbox);
  if (variant === "inline") {
    return (
      <p data-pool-notice className={cn("flex items-start gap-1.5 text-[11.5px] leading-snug text-subtle", className)}>
        <UsersRound className="mt-px size-3 shrink-0" strokeWidth={1.75} aria-hidden />
        <span>{text}</span>
      </p>
    );
  }
  return (
    <div data-pool-notice role="note" className={cn("flex items-start gap-2.5 rounded-lg border border-line-2 bg-panel-2 px-3 py-2.5 text-[12.5px] inset-shadow-highlight", className)}>
      <span className="mt-0.5 grid size-6 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-muted inset-shadow-highlight" aria-hidden>
        <UsersRound className="size-3.5" strokeWidth={1.75} />
      </span>
      <p className="min-w-0 flex-1 leading-relaxed text-soft">{text}</p>
    </div>
  );
}
