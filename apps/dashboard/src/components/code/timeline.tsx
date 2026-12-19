import { CircleCheck, CircleDashed, CircleX, Eye, GitBranch, GitCommitHorizontal, GitMerge, GitPullRequest, GitPullRequestClosed, ListOrdered, MessageSquare, Milestone, Pencil, Tag, UserRound } from "lucide-react";
import type { ReactNode } from "react";
import { Link } from "@/components/link";
import { changesetHref } from "@/components/repo/paths";
import type { ChangeEvent } from "@/lib/change-timeline";
import type { ChangeHistoryEvent } from "@/lib/code-api";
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
  } else if (e.kind === "history") {
    const h = e.event;
    const who = h.by ? <span className="text-fg">{h.by}</span> : null;
    const said: Record<ChangeHistoryEvent["kind"], [ReactNode, ReactNode]> = {
      labeled: [<Tag key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />, <>added the label <span className="text-fg">{h.data.label}</span></>],
      unlabeled: [<Tag key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />, <>removed the label <span className="text-fg">{h.data.label}</span></>],
      assigned: [<UserRound key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />, <>assigned this to <span className="text-fg">{h.data.to}</span></>],
      unassigned: [<UserRound key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />, <>unassigned {h.data.from ? <span className="text-fg">{h.data.from}</span> : "this"}</>],
      milestoned: [<Milestone key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />, <>added this to the <span className="text-fg">{h.data.milestone}</span> milestone</>],
      demilestoned: [<Milestone key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />, <>removed this from the <span className="text-fg">{h.data.milestone}</span> milestone</>],
      renamed: [<Pencil key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />, <>changed the title from <span className="line-through">{h.data.from}</span> to <span className="text-fg">{h.data.to}</span></>],
      draft: [<CircleDashed key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />, "marked this as a draft"],
      ready: [<Eye key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />, "marked this as ready for review"],
      queued: [<ListOrdered key="i" className={`${icon} text-accent`} strokeWidth={1.5} />, <>added this to the merge queue{h.data.lane === "urgent" ? " (urgent)" : ""}</>],
      dequeued: [
        <ListOrdered key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />,
        <>
          removed this from the merge queue
          {h.data.reason ? (
            <>
              : <span className="text-fg">{h.data.reason}</span>
            </>
          ) : null}
        </>,
      ],
      closed: [<GitPullRequestClosed key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />, "closed this"],
      reopened: [<GitPullRequest key="i" className={`${icon} text-ok`} strokeWidth={1.5} />, "reopened this"],
      retargeted: [
        <GitBranch key="i" className={`${icon} text-subtle`} strokeWidth={1.5} />,
        <>
          changed the base branch from <span className="font-mono text-[12px] text-fg">{h.data.from}</span> to{" "}
          <span className="font-mono text-[12px] text-fg">{h.data.to}</span>
        </>,
      ],
      auto_land: [
        <ListOrdered key="i" className={`${icon} ${h.data.on ? "text-accent" : "text-subtle"}`} strokeWidth={1.5} />,
        h.data.on
          ? "turned on auto-land"
          : h.data.reason === "conflict"
            ? "auto-land turned off: it conflicts with the default branch"
            : h.data.reason === "access"
              ? "auto-land turned off: who turned it on can't write the repo now"
              : h.data.reason === "closed"
                ? "auto-land turned off: it was closed"
                : h.data.reason === "squash_too_long" || h.data.reason === "nothing_to_squash"
                  ? "auto-land turned off: it can't be squashed into one commit"
                  : "turned off auto-land",
      ],
    };
    const [m, what] = said[h.kind] ?? [null, h.kind];
    mark = m;
    text = (
      <>
        {who}
        {who ? " " : ""}
        {who ? what : <span className="first-letter:uppercase">{what}</span>}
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
