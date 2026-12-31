import type { ReactNode } from "react";
import type { Blocker } from "@/lib/bot-blocker";
import { colorVars, useBotColor } from "@/lib/bot-color";
import type { BotRow } from "@/lib/bots-api";
import type { TeamRow } from "@/lib/bots-team";
import { BotAvatar } from "./bot-avatar";
import { BotChip } from "./bot-chip";
import { Clock, Countdown } from "./clock";

/** A button at the head's end. */
export const headButton = "grid size-8 place-items-center rounded-lg text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60 data-popup-open:bg-fg/[0.06] data-popup-open:text-fg";

/** The head of a bot's panel, a hint of its colour behind it: its face, its name with the chip, and one `line` under it. `children` are the buttons at its end. */
export function PanelHead({ bot: b, row: r, page = false, onFace, line, children }: { bot: Pick<BotRow, "owner" | "handle" | "avatar" | "display_name">; row: Pick<TeamRow, "state" | "activity" | "asleep">; page?: boolean; onFace?: () => void; line: ReactNode; children: ReactNode }) {
  const color = useBotColor(b.owner, b.handle, b.avatar);
  return (
    <header className="@container relative shrink-0 border-b border-line" style={{ ["--tint" as string]: colorVars(color).fill }}>
      <span aria-hidden className="pointer-events-none absolute inset-0 bg-[color-mix(in_oklab,var(--tint)_6%,transparent)]" />
      <div className={`relative flex min-h-14 items-center gap-1 py-2 pr-2 ${page ? "pl-4 sm:pl-5" : "pl-4"}`}>
        <button type="button" onClick={onFace} aria-label={`${b.display_name}'s profile`} className="mr-2 shrink-0 rounded-full outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
          <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={page ? 34 : 32} state={r.state} activity={r.activity} asleep={r.asleep} look />
        </button>
        <div className="min-w-0 flex-1">
          <h1 className="flex min-w-0 items-center gap-1.5 leading-tight">
            <span className="truncate text-[14.5px] font-semibold tracking-[-0.025em]">{b.display_name}</span>
            <BotChip />
          </h1>
          {line}
        </div>
        {children}
      </div>
    </header>
  );
}

/**
 * What it's doing ("Reading src/lib.rs · 0:23"), what it asks, or why it can't run with the one
 * thing that fixes it; idle and able, what it does.
 */
export function StateLine({ row: r, about, blocker, busy, onFix, now }: { row: TeamRow; about: string; blocker: Blocker | null; busy: boolean; onFix: (k: NonNullable<Blocker["fix"]>["kind"]) => void; now: number }) {
  const doing = r.kind === "working" || r.kind === "asks";
  if (!doing && blocker)
    return (
      <p key={blocker.text} className="fade-in mt-0.5 flex min-w-0 items-baseline gap-1.5 text-[12px] text-muted">
        <span className="min-w-0 truncate">{blocker.text}</span>
        {blocker.until !== null && blocker.until > now && (
          <span className="shrink-0 text-subtle">
            · <Countdown at={blocker.until} />
          </span>
        )}
        {blocker.fix && (
          <button type="button" disabled={busy} onClick={() => onFix(blocker.fix!.kind)} className="shrink-0 font-medium text-accent hover:underline disabled:opacity-50">
            {blocker.fix.label}
          </button>
        )}
      </p>
    );
  if (!r.line || (r.kind === "idle" && r.tone !== "danger"))
    return about ? (
      <p key="about" className="fade-in mt-0.5 truncate text-[12px] text-muted">
        {about}
      </p>
    ) : null;
  return (
    <p key={`${r.kind}:${r.line}:${r.arg}`} className={`fade-in mt-0.5 flex min-w-0 items-baseline gap-1.5 text-[12px] ${r.kind === "asks" ? "text-accent" : r.tone === "danger" ? "text-danger" : r.kind === "working" ? "text-fg/80" : "text-muted"}`}>
      <span className={`min-w-0 truncate ${r.kind === "working" ? "shimmer" : ""}`}>
        {r.line}
        {r.arg && <span className={`text-muted ${r.code ? "font-mono text-[11.5px]" : ""}`}> {r.arg}</span>}
      </span>
      {r.since !== null && r.kind === "working" && <Clock from={r.since} running now={now} className="shrink-0 !text-[11.5px] text-subtle" />}
      {r.until !== null && (
        <span className="shrink-0 text-subtle">
          · <Countdown at={r.until} />
        </span>
      )}
    </p>
  );
}
