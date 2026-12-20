import { Box, KeyRound } from "lucide-react";
import type { CSSProperties } from "react";
import { Link } from "@/components/link";
import type { BotRequest, PlatformAsk } from "@/lib/bots-api";
import { approvalHref, askLine, askText, type AskLine } from "@/lib/bot-platform";
import { useViewer } from "@/lib/viewer";
import { Busy } from "./session-parts";
import type { Answering } from "./request-answer";

/**
 * A bot's call on roll's platform that asks its person (docs/code/bots.md §5.14): one line saying
 * what and where ("Create Redis cache in project Shop · production"), Yes and No. The call's route and tool are
 * the line's tooltip, never on the surface; a lend says the value isn't shown, to the bot or here.
 * Its arguments are on the approvals page, linked when it matters: the bot read something from
 * outside first, or deciding it takes a fresh second factor.
 */

type Asking = BotRequest & { platform: PlatformAsk };
export const isPlatformAsk = (r: BotRequest): r is Asking => !!r.platform;

/** roll code's operator, as a card's `for_user` names it. */
const OPERATOR = "roll";

/**
 * Whether the viewer may answer `r` (`requests::may_answer`): a platform card only by its own
 * person, and the operator's own only by an admin. Anyone else sees whose yes it waits for, never
 * buttons that would answer a 404. Any other request: yes (the server decides as before).
 */
export function useMayAnswer(r: BotRequest): boolean {
  const v = useViewer();
  if (!r.platform) return true;
  if (v.status !== "signed_in") return false;
  if (r.for_user === OPERATOR) return v.admin;
  return !!v.handle && !!r.for_user && v.handle.toLowerCase() === r.for_user.toLowerCase();
}

/** "Waits for @ana's yes", where the viewer can't give it. */
export function WaitsFor({ request: r }: { request: BotRequest }) {
  return <span className="text-[12px] text-subtle">{r.for_user === OPERATOR || !r.for_user ? "Waits for an admin's yes" : `Waits for @${r.for_user}'s yes`}</span>;
}

/** "It read something from outside first", with the approval's details a click away. */
function Outside({ approval }: { approval: string }) {
  return (
    <p className="mt-1 pl-[22px] text-[12px] text-subtle">
      It read something from outside first, so this one asks you.{" "}
      <Link href={approvalHref(approval)} className="text-muted underline-offset-2 hover:text-fg hover:underline">
        Details
      </Link>
    </p>
  );
}

/** The line itself, names in mono and the project in the foreground. */
export function AskWords({ line: a, className = "" }: { line: AskLine; className?: string }) {
  const Icon = a.hidden || /password/.test(a.verb) ? KeyRound : Box;
  return (
    <p className={`flex min-w-0 items-baseline gap-2 ${className}`} title={a.call ?? undefined}>
      <Icon aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
      <span className="min-w-0 text-pretty wrap-anywhere">
        {a.verb}
        {a.thing && ` ${a.thing}`}
        {a.name && <> <code className="rounded bg-fg/[0.06] px-1 py-px font-mono text-[0.9em]">{a.name}</code></>}
        {a.to && <> {a.to}</>}
        {a.project && (
          <>
            {" "}in project <span className="font-medium text-fg">{a.project}</span>
          </>
        )}
        {a.environment && <span className="text-muted"> · {a.environment}</span>}
        {a.hidden && <span className="text-subtle"> · value not shown</span>}
      </span>
    </p>
  );
}

/** The card's words wherever a request shows (Needs you, the session): the line, and why it asks when it read something outside first. */
export function PlatformWords({ request: r, size }: { request: Asking; size: "card" | "inline" }) {
  const a = askLine(r);
  return (
    <>
      <AskWords line={a} className={`${size === "card" ? "text-[14px]" : "text-[13.5px]"} font-medium text-fg`} />
      {a.outside && <Outside approval={r.platform.approval} />}
    </>
  );
}

/** Yes and No in the chat, the bot's line beside them. A delete's or a password's Yes is the one in danger. */
export function PlatformCard({ request: r, handle, answering: x }: { request: Asking; handle: string; answering: Answering }) {
  const a = askLine(r);
  const may = useMayAnswer(r);
  const yes = may ? r.options.find((o) => o.id === "approve") : undefined;
  const no = may ? r.options.find((o) => o.id === "decline") : undefined;
  const button = "inline-flex h-7 items-center rounded-lg px-2.5 text-[12.5px] font-medium transition outline-none focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-50 max-sm:min-h-9";
  return (
    <div role="group" aria-label={`@${handle} asks: ${askText(a)}`} style={{ "--pop-from": "4px" } as CSSProperties} className="pop-in ml-9 rounded-xl border border-line bg-fg/[0.02] px-3.5 py-2.5">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <AskWords line={a} className="flex-1 basis-60 text-[13.5px] text-fg/90" />
        <div className="ml-auto flex shrink-0 items-center gap-1.5">
          {!may && <WaitsFor request={r} />}
          {no && (
            <button type="button" disabled={x.busy !== null} onClick={() => void x.answer(no.id, "No")} className={`${button} border border-line text-fg/85 hover:border-line-2 hover:text-fg`}>
              {x.busy === no.id ? <Busy on>No</Busy> : "No"}
            </button>
          )}
          {yes && (
            <button
              type="button"
              disabled={x.busy !== null}
              onClick={() => void x.answer(yes.id, "Yes")}
              className={`${button} ${a.danger ? "border border-danger/40 text-danger hover:border-danger/70" : "bg-fg text-bg hover:opacity-90"}`}
            >
              {x.busy === yes.id ? <Busy on>Yes</Busy> : "Yes"}
            </button>
          )}
        </div>
      </div>
      {a.outside && <Outside approval={r.platform.approval} />}
      {x.error && (
        <p role="alert" className="mt-1.5 pl-[22px] text-[12px] text-danger">
          {x.error}
          {x.errorCode === "fresh_factor_required" && (
            <>
              {" "}
              <Link href={approvalHref(r.platform.approval)} className="text-fg/85 underline-offset-2 hover:underline">
                Decide it on the approvals page
              </Link>
            </>
          )}
        </p>
      )}
    </div>
  );
}
