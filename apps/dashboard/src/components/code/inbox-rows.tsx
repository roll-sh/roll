import {
  AtSign, Bell, BellOff, Check, CircleDot, CircleX, GitMerge, GitPullRequest, GitPullRequestClosed, GitPullRequestDraft,
  Mail, MailOpen, MessageSquare, MessageSquareCode, MoreHorizontal, Tag, type LucideIcon,
} from "lucide-react";
import type { ReactNode } from "react";
import { Menu } from "@/components/agents/menu";
import { cn } from "@/components/agents/ui/cn";
import { BotChip } from "@/components/bots/bot-chip";
import { Link } from "@/components/link";
import { releaseHref } from "@/components/repo/paths";
import { ago } from "@/components/ui";
import type { Change, InboxItem, WorkItem } from "@/lib/code-api";
import type { ReviewAsk } from "@/lib/home-waiting";
import type { Whose } from "@/lib/org-scope";
import { OwnerMark } from "../workspace/owner-mark";

type Subject = { repo: string; title: string; number: number; tag?: string | null };
const suffix = ({ number, tag }: Pick<Subject, "number" | "tag">) => number ? `#${number}` : ` ${tag ?? ""}`;
export const label = (i: InboxItem) => i.repo + suffix(i.subject);

// A notification opens the comment that caused it, including when it's also a pending review.
const href = (i: InboxItem) =>
  i.subject.kind === "release" ? releaseHref(i.repo, i.subject.tag ?? "") : `/${i.repo}/${i.subject.kind === "work" ? "work" : "changes"}/${i.subject.number}${i.comment ? `#${i.comment}` : ""}`;

const icons = {
  mention: AtSign,
  reply: MessageSquare,
  assigned: CircleDot,
  review_requested: GitPullRequest,
  reviewed: MessageSquareCode,
  released: Tag,
  landed: GitMerge,
  closed: GitPullRequestClosed,
  failed: CircleX,
  subscribed: GitPullRequestClosed,
  auto_land: GitMerge,
} satisfies Record<InboxItem["reason"], LucideIcon>;

function why({ actor, reason, subject }: InboxItem) {
  if (reason === "landed") return "Your pull request landed";
  if (reason === "closed") return "Your pull request was closed";
  if (reason === "failed") return "A check failed";
  if (reason === "subscribed") return subject.state === "landed" ? "A pull request you follow landed" : "A pull request you follow was closed";
  if (reason === "auto_land") return subject.state === "landed" ? "Auto-land landed it" : "Auto-land turned off (its timeline says why)";
  const action = {
    mention: "mentioned you",
    assigned: "assigned it to you",
    review_requested: "requested your review",
    reviewed: "reviewed your pull request",
    released: "published a release you watch",
    reply: "replied",
  }[reason];
  if (actor.kind === "person") return `${actor.name || actor.user} ${action}`;
  return <>{actor.handle ? `@${actor.handle}` : "A bot"} <BotChip /> {action}</>;
}

/** Keep the same columns across sections. When the panel narrows, the repository moves
 * next to the reason and the time sits above the action menu. */
function Row({
  icon: Icon, subject, link, updated, detail, status, item, index, selected, onOpen, whose, children,
}: {
  icon: LucideIcon;
  subject: Subject;
  link: string;
  updated: number;
  detail?: ReactNode;
  status?: string;
  item?: InboxItem;
  index?: number;
  selected?: boolean;
  onOpen?: () => void;
  /** Whose repository it is, where the list has several owners'. */
  whose?: Whose;
  children?: ReactNode;
}) {
  const date = new Date(updated * 1000);
  const title = subject.title || subject.tag || subject.repo;
  return (
    <li
      data-inbox-row={index}
      aria-current={selected || undefined}
      className={cn("group relative flex items-center transition-colors duration-150 motion-reduce:transition-none", selected ? "bg-accent/[0.08]" : "hover:bg-fg/[0.035]")}
    >
      <Link href={link} onClick={onOpen} className="flex min-h-14 min-w-0 flex-1 items-start gap-2.5 py-3 pr-3 pl-6 -outline-offset-2 @2xl:items-center @2xl:gap-3.5 @2xl:py-2.5 @2xl:pr-5 @2xl:pl-8">
        <span aria-hidden className="relative flex h-5 shrink-0 items-center">
          {item && !item.read && <i className="absolute -left-3.5 size-1.5 rounded-full bg-accent @2xl:-left-5" />}
          <Icon className={cn("size-4", item?.reason === "failed" ? "text-danger" : "text-muted")} />
        </span>
        <span className="flex min-w-0 flex-1 flex-wrap items-center gap-x-1.5 text-[12.5px] leading-[18px] text-muted @2xl:flex-nowrap @2xl:gap-x-3">
          <span className="contents @2xl:block @2xl:min-w-0 @2xl:flex-1">
            <span
              title={title}
              className={cn("line-clamp-3 w-full text-[13.5px] leading-5 tracking-[-0.013em] wrap-anywhere @2xl:line-clamp-1", item?.read ? "font-[430] text-soft" : "font-[550] text-fg")}
            >
              {title}
            </span>
            {detail && <span className="block truncate">{detail}</span>}
          </span>
          {status && <span className="shrink-0 rounded-[5px] border border-line-2 px-1.5 text-[11px]">{status}</span>}
          <span className="flex max-w-full items-center font-mono text-[11.5px] text-subtle @2xl:max-w-[35%]" title={subject.repo + suffix(subject)}>
            {whose && <span className="mr-1.5 flex shrink-0"><OwnerMark whose={whose} size={14} /></span>}
            <span className="truncate">{subject.repo}</span>
            <span className="max-w-[65%] shrink-0 truncate whitespace-pre">{suffix(subject)}</span>
          </span>
          {item && !item.read && <span className="sr-only">Unread</span>}
        </span>
        <span className={cn(
          "flex shrink-0 items-center justify-end gap-2 text-[12px] leading-5 whitespace-nowrap text-muted tabular-nums @xl:pointer-fine:w-[86px] @2xl:w-[86px]",
          item && "@xl:pointer-fine:group-hover:opacity-0 @xl:pointer-fine:group-focus-within:opacity-0",
        )}>
          {item?.muted && <BellOff aria-label="Muted" className="size-3.5" />}
          <time dateTime={date.toISOString()} title={date.toLocaleString()}>{ago(updated)}</time>
        </span>
      </Link>
      {children}
    </li>
  );
}

export function ReviewRow({ ask, whose }: { ask: ReviewAsk; whose?: Whose }) {
  return (
    <Row
      icon={GitPullRequest}
      link={`/${ask.repo}/changes/${ask.number}`}
      subject={ask}
      detail="Review requested"
      status={ask.required ? "Required" : undefined}
      updated={ask.requested_at}
      whose={whose}
    />
  );
}

export function WorkRow({ row, kind, whose }: { row: Change | WorkItem; kind: "changes" | "work"; whose?: Whose }) {
  const draft = "draft" in row && row.draft;
  return (
    <Row
      icon={kind === "work" ? CircleDot : draft ? GitPullRequestDraft : GitPullRequest}
      link={`/${row.repo}/${kind}/${row.number}`}
      subject={row}
      status={draft ? "draft" : row.state}
      updated={row.updated_at}
      whose={whose}
    />
  );
}

export function NotificationRow({
  item, index, selected, required, whose, onRead, onMute, onDone,
}: {
  item: InboxItem;
  index: number;
  selected: boolean;
  required?: boolean;
  whose?: Whose;
  onRead: () => void;
  onMute: () => void;
  onDone: () => void;
}) {
  const subject = label(item);
  const actions: { key: string; label: string; icon: LucideIcon; run: () => void; pressed?: boolean }[] = [
    { key: "read", label: item.read ? "Mark unread" : "Mark read", icon: item.read ? Mail : MailOpen, run: onRead },
    ...(item.subject.kind === "release" ? [] : [{ key: "mute", label: item.muted ? "Unmute" : "Mute", icon: item.muted ? Bell : BellOff, run: onMute, pressed: item.muted }]),
    ...(item.done ? [] : [{ key: "done", label: "Done", icon: Check, run: onDone }]),
  ];
  return (
    <Row
      icon={item.reason === "subscribed" && item.subject.state === "landed" ? GitMerge : icons[item.reason]}
      link={href(item)}
      onOpen={item.read ? undefined : onRead}
      subject={{ ...item.subject, repo: item.repo }}
      detail={why(item)}
      status={required ? "Required" : undefined}
      updated={item.updated_at}
      item={item}
      index={index}
      selected={selected}
      whose={whose}
    >
      <div className="pointer-events-none absolute top-1/2 right-2 hidden -translate-y-1/2 items-center opacity-0 transition-opacity duration-150 group-focus-within:pointer-events-auto group-focus-within:opacity-100 group-hover:pointer-events-auto group-hover:opacity-100 motion-reduce:transition-none @xl:pointer-fine:flex">
        {actions.map(({ key, label, icon: Icon, run, pressed }) => (
          <button
            key={key}
            type="button"
            onClick={run}
            aria-label={`${label}: ${subject}`}
            aria-pressed={pressed}
            title={key === "mute" ? `${label} · Only mentions notify you while muted` : label}
            className="grid size-8 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg motion-reduce:transition-none"
          >
            <Icon className="size-4" />
          </button>
        ))}
      </div>
      <div className="absolute right-0.5 bottom-0 flex @xl:static @xl:pr-1 @xl:pointer-fine:hidden">
        <Menu
          label={`Actions for ${subject}`}
          trigger={<MoreHorizontal className="size-4" />}
          triggerClassName="grid h-7 w-9 place-items-center rounded-md text-muted hover:bg-fg/[0.06] pointer-coarse:h-8 @xl:h-9"
          items={actions.map(({ label, icon: Icon, run }) => ({ label, icon: <Icon />, onSelect: run }))}
        />
      </div>
    </Row>
  );
}
