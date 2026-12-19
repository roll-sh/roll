import { GitBranchPlus } from "lucide-react";
import type { CSSProperties } from "react";
import type { BotRequest, GithubCard } from "@/lib/bots-api";
import { ImportProgress } from "./import-progress";
import { Busy } from "./session-parts";
import type { Answering } from "./request-answer";

/**
 * A bot's GitHub import (docs/code/bots.md §4.6, §8.7), through its owner's one GitHub connection:
 * one yes that imports the repository and gives the bot access, then the import followed live. An
 * owner with no connection asks its admins in its settings, never in a chat.
 */

type Carded = BotRequest & { github: GithubCard };
const card = "pop-in ml-9 rounded-xl border border-line bg-fg/[0.02] px-3.5 py-2.5";
const rising = { "--pop-from": "4px" } as CSSProperties;
const button = "inline-flex h-7 items-center rounded-lg px-2.5 text-[12.5px] font-medium transition outline-none focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-50 max-sm:min-h-9";
const quiet = `${button} border border-line text-fg/85 hover:border-line-2 hover:text-fg`;
const solid = `${button} bg-fg text-bg hover:opacity-90`;

/** Import this repository and give the bot access: the server's one line, Import and Decline. */
export function GithubImportCard({ request: r, handle, answering: x }: { request: Carded; handle: string; answering: Answering }) {
  const yes = r.options.find((o) => o.id === "approve");
  const no = r.options.find((o) => o.id === "decline");
  return (
    <div role="group" aria-label={`@${handle} asks: ${r.title}`} style={rising} className={card}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <p className="flex min-w-0 flex-1 basis-60 items-baseline gap-2 text-[13.5px] text-fg/90">
          <GitBranchPlus aria-hidden strokeWidth={1.5} className="size-3.5 shrink-0 translate-y-[2px] text-subtle" />
          <span className="min-w-0 text-pretty wrap-anywhere">
            {r.title}
            {r.github.visibility === "public" && <span className="ml-1.5 rounded border border-line px-1 py-px text-[11px] text-muted">Public: anyone can read it</span>}
          </span>
        </p>
        <div className="ml-auto flex shrink-0 items-center gap-1.5">
          {no && (
            <button type="button" disabled={x.busy !== null} onClick={() => void x.answer(no.id, no.label)} className={quiet}>
              {x.busy === no.id ? <Busy on>{no.label}</Busy> : no.label}
            </button>
          )}
          {yes && (
            <button type="button" disabled={x.busy !== null} onClick={() => void x.answer(yes.id, yes.label)} className={solid}>
              {x.busy === yes.id ? <Busy on>Importing</Busy> : yes.label}
            </button>
          )}
        </div>
      </div>
      {x.error && (
        <p role="alert" className="mt-1.5 pl-[22px] text-[12px] text-danger">
          {x.error}
        </p>
      )}
    </div>
  );
}


/** An answered import card, kept where it was: what was imported and how it's going, or why it didn't. */
export function ImportOutcome({ request: r }: { request: Carded }) {
  if (r.github.action !== "import" || r.state === "open") return null;
  const g = r.answer?.github;
  const declined = r.answer?.option === "decline";
  return (
    <div role="status" className="bot-arrive ml-9 flex min-w-0 flex-wrap items-center gap-x-2 border-l-2 border-line-2 pl-3 text-[13px]">
      <span className="min-w-0 truncate text-muted">{r.title}</span>
      <span className="text-[12px]">
        {declined ? <span className="text-subtle">Declined. Nothing was imported.</span> : g && "error" in g ? <span className="text-danger">{g.error}</span> : g?.import ? <ImportProgress imp={g.import} /> : <span className="text-subtle">{r.state === "expired" ? "Nobody answered in time." : "Imported"}</span>}
      </span>
    </div>
  );
}
