import { CircleCheck, CircleX, GitCommitHorizontal, GitMerge, GitPullRequestClosed, MessageSquare } from "lucide-react";
import type { ReactNode } from "react";
import { Link } from "@/components/link";
import { changesetHref } from "@/components/repo/paths";
import type { ChangeEvent } from "@/lib/change-timeline";
import { shortId } from "@/lib/code-names";
import { reviewerName } from "@/lib/review";
import { ago, formatDateTime } from "@/lib/time";

const icon = "size-3.5 shrink-0";
const verdicts = { approve: "approved", request_changes: "requested changes", comment: "reviewed" } as const;

/**
 * One line of a pull request's conversation that isn't a comment: a push (with its changes a click
 * away, where the page can show them), a review (its card is under Reviews) or how it ended.
 */
function EventLine({ e, repo, now, onShow }: { e: ChangeEvent; repo: string; now: number; onShow?: (revision: number) => void }) {
  let mark: ReactNode;
  let text: ReactNode;
  if (e.kind === "push") {
    mark = <GitCommitHorizontal className={`${icon} text-subtle`} strokeWidth={1.5} />;
    text = (
      <>
        {e.by ? (
          <>
            <span className="text-fg">{e.by.agent ? `${e.by.name}'s agent` : e.by.name}</span> {e.rebased ? "rebased and pushed" : "pushed"} revision {e.revision}
          </>
        ) : (
          <>
            Revision {e.revision} {e.rebased ? "pushed, rebased" : "pushed"}
          </>
        )}{" "}
        <span className="font-mono text-[11.5px] text-subtle">{shortId(e.head)}</span>
        {e.summary && <span className="max-w-[28rem] min-w-0 truncate text-fg">{e.summary}</span>}
        {onShow && e.showable && (
          <button type="button" onClick={() => onShow(e.revision)} className="text-accent hover:underline">
            Show its changes
          </button>
        )}
      </>
    );
  } else if (e.kind === "review") {
    const r = e.review;
    const dim = r.dismissed || r.stale;
    mark =
      r.verdict === "approve" ? (
        <CircleCheck className={`${icon} ${dim ? "text-subtle" : "text-ok"}`} strokeWidth={1.5} />
      ) : r.verdict === "request_changes" ? (
        <CircleX className={`${icon} ${dim ? "text-subtle" : "text-danger"}`} strokeWidth={1.5} />
      ) : (
        <MessageSquare className={`${icon} text-subtle`} strokeWidth={1.5} />
      );
    text = (
      <>
        <span className="text-fg">{r.reviewer.kind === "roll" ? "roll" : reviewerName(r.reviewer)}</span> {verdicts[r.verdict] ?? "reviewed"}
        <span className="text-subtle">revision {r.revision}</span>
        {r.dismissed && <span className="text-subtle">· dismissed</span>}
        <a href={`#review-${r.id}`} className="text-accent hover:underline">
          View
        </a>
      </>
    );
  } else if (e.kind === "landed") {
    mark = <GitMerge className={`${icon} text-accent`} strokeWidth={1.5} />;
    text = (
      <>
        {e.by ? (
          <>
            <span className="text-fg">{e.by}</span> landed it as
          </>
        ) : (
          "Landed as"
        )}
        <Link href={changesetHref(repo, e.as)} className="font-mono text-[11.5px] text-fg hover:text-accent">
          {shortId(e.as)}
        </Link>
      </>
    );
  } else {
    mark = <GitPullRequestClosed className={`${icon} text-subtle`} strokeWidth={1.5} />;
    text = e.by ? (
      <>
        <span className="text-fg">{e.by}</span> closed this
      </>
    ) : (
      "Closed"
    );
  }
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-0.5 px-4 text-[12.5px] text-muted">
      {mark}
      {text}
      <span className="text-subtle">
        ·{" "}
        <time dateTime={new Date(e.at * 1000).toISOString()} title={`${formatDateTime(e.at)} UTC`}>
          {ago(e.at, now)}
        </time>
      </span>
    </div>
  );
}

/** A pull request's events as a conversation interleaves them with its comments, by time. */
export function timelineItems(events: readonly ChangeEvent[], repo: string, onShow?: (revision: number) => void) {
  const now = Math.floor(Date.now() / 1000);
  return events.map((e) => ({ id: e.id, at: e.at, node: <EventLine e={e} repo={repo} now={now} onShow={onShow} /> }));
}
