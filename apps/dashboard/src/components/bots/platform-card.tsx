import { Box, KeyRound } from "lucide-react";
import type { CSSProperties } from "react";
import { Link } from "@/components/link";
import type { BotRequest, PlatformAsk } from "@/lib/bots-api";
import { approvalHref, askLine, askText, optionsOf, sentOf, showsAll, type AskLine } from "@/lib/bot-platform";
import { useViewer } from "@/lib/viewer";
import { SentLines } from "../sent-lines";
import { Busy } from "./session-parts";
import type { Answering } from "./request-answer";

/**
 * A bot's call on roll's platform that asks its person (docs/code/bots.md §5.14): one line saying
 * what and where ("Create Redis cache in project Shop · production"), everything it sends, Yes and
 * No. A secret in it is said to be hidden, and a lend that its value isn't shown. A call the card
 * can't show whole has no Yes: "Open the request" leads to the approvals page, which shows it.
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

const NOTE = "mt-1.5 pl-[22px] text-[12px] text-pretty wrap-anywhere text-subtle";

/** Under the line: what the call sends, what else a yes means, why it asks, and that not all of it is here. */
function Rest({ request: r, line: a }: { request: Asking; line: AskLine }) {
  const p = r.platform;
  const { covers = null, because = null } = p.call ?? {};
  return (
    <>
      {/* Whole and in sight where it's a yes away; one answered elsewhere may scroll. */}
      <SentLines lines={sentOf(p)} className={`mt-2 ml-[22px] rounded-lg border border-line bg-bg/60 px-3 py-2 ${showsAll(p) ? "" : "max-h-56 overflow-y-auto"}`} />
      {p.into && !showsAll(p) && <p className={NOTE}>It goes into {p.into}, not the space this chat works in.</p>}
      {covers && <p className={NOTE}>One yes covers all of it: {covers}.</p>}
      {a.reveals && <p className={NOTE}>The bot gets the passwords or keys in its answer.</p>}
      {because && <p className={NOTE}>{because}</p>}
      {a.outside && (
        <p className={NOTE}>
          It read something from outside first, so this one asks you.{" "}
          <Link href={approvalHref(p.approval)} className="text-muted underline-offset-2 hover:text-fg hover:underline">
            Details
          </Link>
        </p>
      )}
      {!showsAll(p) && r.state === "open" && <p className={NOTE}>Not all of it is shown here.</p>}
    </>
  );
}

/** In a yes's place, where the card doesn't show the whole call. */
export function OpenRequest({ request: r, className }: { request: Asking; className: string }) {
  if (showsAll(r.platform) || r.state !== "open") return null;
  return (
    <Link href={approvalHref(r.platform.approval)} className={`${className} bg-fg text-bg hover:opacity-90`}>
      Open the request
    </Link>
  );
}

/** An answer that has to be given on the approvals page: with a fresh second factor, or once all of it was seen. */
export function DecideThere({ approval, code }: { approval: string; code: string | null }) {
  if (code !== "fresh_factor_required" && code !== "see_it_in_roll") return null;
  return (
    <>
      {" "}
      <Link href={approvalHref(approval)} className="text-fg/85 underline-offset-2 hover:underline">
        Decide it on the approvals page
      </Link>
    </>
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
        {a.thing && `${a.apart ? " ·" : ""} ${a.thing}`}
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

/** The card's words wherever a request shows (Needs you, the session): the line, and everything under it. */
export function PlatformWords({ request: r, size }: { request: Asking; size: "card" | "inline" }) {
  const a = askLine(r);
  return (
    <>
      <AskWords line={a} className={`${size === "card" ? "text-[14px]" : "text-[13.5px]"} font-medium text-fg`} />
      <Rest request={r} line={a} />
    </>
  );
}

/** Yes and No in the chat, the bot's line beside them. A delete's or a password's Yes is the one in danger. */
export function PlatformCard({ request: r, handle, answering: x }: { request: Asking; handle: string; answering: Answering }) {
  const a = askLine(r);
  const may = useMayAnswer(r);
  const options = may ? optionsOf(r) : [];
  // Going into another space, its yes names the space ("In acme").
  const yes = options.find((o) => o.id !== "decline");
  const no = options.find((o) => o.id === "decline");
  const said = yes?.id === "approve" ? "Yes" : (yes?.label ?? "");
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
              onClick={() => void x.answer(yes.id, said)}
              className={`${button} ${a.danger ? "border border-danger/40 text-danger hover:border-danger/70" : "bg-fg text-bg hover:opacity-90"}`}
            >
              {x.busy === yes.id ? <Busy on>{said}</Busy> : said}
            </button>
          )}
          {may && <OpenRequest request={r} className={button} />}
        </div>
      </div>
      <Rest request={r} line={a} />
      {x.error && (
        <p role="alert" className="mt-1.5 pl-[22px] text-[12px] text-danger">
          {x.error}
          <DecideThere approval={r.platform.approval} code={x.errorCode} />
        </p>
      )}
    </div>
  );
}
