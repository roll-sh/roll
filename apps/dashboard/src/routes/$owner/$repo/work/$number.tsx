import { createFileRoute, notFound, redirect, useRouter } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { CircleCheck, CircleDot, CircleSlash, GitPullRequest, LoaderCircle, type LucideIcon } from "lucide-react";
import { ConversationView } from "@/components/bots/comments";
import { MilestoneField } from "@/components/code/milestone-field";
import { MuteToggle } from "@/components/code/mute-toggle";
import { BlockedByField } from "@/components/code/blocked-by";
import { DelegateField } from "@/components/bots/delegate-field";
import { GoalStrip, useGoal } from "@/components/bots/goal-strip";
import { useConversation } from "@/components/bots/use-conversation";
import { EditableBody, EditableTitle, IssueClose, LabelsField, PriorityField } from "@/components/code/edit-in-place";
import { codeApi } from "@/lib/code-api";
import { goalHref } from "@/lib/bot-goal";
import { SourceBadge } from "@/components/code/shared";
import { Link } from "@/components/link";
import { changeHref } from "@/components/repo/paths";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import type { WorkItem } from "@/lib/code-api";
import { excerpt, repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { ago } from "@/lib/time";
import { canChange, useViewer } from "@/lib/viewer";

const STATE: Record<WorkItem["state"], { label: string; icon: LucideIcon }> = {
  open: { label: "Open", icon: CircleDot },
  claimed: { label: "In progress", icon: LoaderCircle },
  review: { label: "In review", icon: GitPullRequest },
  done: { label: "Done", icon: CircleCheck },
  closed: { label: "Closed", icon: CircleSlash },
};

/**
 * One issue (`/{owner}/{repo}/work/{number}`), read by anyone who can read the repo: its
 * description, its comments (where a bot is mentioned, answers and keeps its one comment up to
 * date), and on the side who answers for it and which bot does it (docs/code/bots.md §5.3), its
 * labels and its pull requests. Writers hand it to a bot there, or take it back.
 */
export const Route = createFileRoute("/$owner/$repo/work/$number")({
  loader: async ({ context: { repo }, params }) => {
    const n = Number(params.number);
    if (!Number.isSafeInteger(n) || n < 1) throw notFound();
    const data = await import("@/lib/repo-data");
    const { item, now, comments } = await data.workItem(repo, n);
    // The pull request with this number, when it isn't an issue (the shared numbers, as above).
    if (!item && (await data.change(repo, params.number))) throw redirect({ to: "/$owner/$repo/changes/$number", params, statusCode: 308 });
    return { item: or404(item), now, comments };
  },
  head: ({ match, loaderData, params: { number } }) => {
    const w = loaderData?.item;
    return repoHead(match, w ? `${w.title} · #${w.number}` : `Issue ${number}`, { description: w && excerpt(w.body), card: `work/${number}` });
  },
  component: IssuePage,
  pendingComponent: () => <TableSkeleton rows={4} />,
});

function IssuePage() {
  const repo = Route.useRouteContext().repo;
  const { item: w, now, comments: served } = Route.useLoaderData();
  const viewer = useViewer();
  const router = useRouter();
  const signedIn = viewer.status === "signed_in";
  const handle = signedIn ? viewer.handle : null;
  const writer = canChange(viewer, repo);
  // One read of the comments and sessions for the thread and the delegate beside it.
  const conv = useConversation({ kind: "work", id: w.id, repo: repo.full_name }, handle, served);
  const sessions = conv.state.status === "ready" ? conv.state.sessions : [];
  const bots = conv.state.status !== "absent";
  // A lead's goal: its strip above the comments, and the lead's comment links to the team view.
  const goal = useGoal(w.id, signedIn && conv.state.status === "ready");
  const { label, icon: Icon } = STATE[w.state];
  // Its writers change it where it's shown (GitHub's, Linear's), then the page reads it again.
  const update = async (patch: Parameters<typeof codeApi.updateWork>[1]) => {
    await codeApi.updateWork(w.id, patch);
    await router.invalidate();
  };
  const open = w.state !== "done" && w.state !== "closed";
  return (
    <div className="space-y-8">
      <header>
        <EditableTitle value={w.title} canEdit={writer} onSave={(title) => update({ title })}>
          <h1 className="text-[24px] leading-tight font-semibold tracking-[-0.04em] text-balance">
            {w.title} <span className="font-normal text-subtle">#{w.number}</span>
          </h1>
        </EditableTitle>
        <div className="mt-3 flex flex-wrap items-center gap-x-2.5 gap-y-1.5 text-[13px] text-muted">
          <span className="inline-flex h-6 items-center gap-1.5 rounded-full border border-line-2 px-2.5 text-[12px] text-fg/85">
            <Icon className="size-3.5" />
            {w.state === "closed" && w.duplicate_of ? (
              <>
                Closed as duplicate of{" "}
                <Link href={`/${repo.full_name}/work/${w.duplicate_of}`} className="hover:underline">
                  #{w.duplicate_of}
                </Link>
              </>
            ) : (
              label
            )}
          </span>
          <span>
            {w.author ? (
              <>
                <Link href={`/${w.author.name}`} className="font-medium text-fg/85 hover:underline">
                  {w.author.display_name || w.author.name}
                </Link>{" "}
                opened it {ago(w.created_at, now)}
              </>
            ) : (
              <>opened {ago(w.created_at, now)}</>
            )}
            {w.updated_at - w.created_at > 60 && <> · updated {ago(w.updated_at, now)}</>}
          </span>
          {w.source !== "native" && <SourceBadge source={w.source} url={w.github_url} />}
          {writer && (
            <span className="ml-auto">
              <IssueClose
                open={open}
                onState={(state) => update({ state })}
                onDuplicate={(n) => update({ duplicate_of: n })}
              />
            </span>
          )}
        </div>
      </header>

      <div className="grid gap-10 lg:grid-cols-[minmax(0,1fr)_17rem]">
        <div className="min-w-0 space-y-8">
          <section className="rounded-xl border border-line bg-panel px-6 py-5">
            <EditableBody repo={w.repo} value={w.body} canEdit={writer} onSave={(body) => update({ body })} className="text-[14px]" />
          </section>
          {goal && <GoalStrip goal={goal} viewer={handle} />}
          <ConversationView
            conv={conv}
            team={goal ? { bot: goal.lead.id, href: goalHref(goal.lead.owner, goal.lead.handle, goal.work.id) } : null}
            subject={{ kind: "work", id: w.id, repo: repo.full_name }}
            viewer={{ handle, writer }}
            signedIn={signedIn}
            org={repo.owner_kind === "org"}
            title="Comments"
          />
        </div>

        <aside className="min-w-0 space-y-7 lg:border-l lg:border-line lg:pl-7">
          {(bots || w.assignee) && (
            <DelegateField
              work={w.id}
              repo={repo.full_name}
              assignee={w.assignee ?? null}
              delegate={w.delegate ?? null}
              sessions={sessions}
              writer={writer && bots}
              canAssign={writer}
              me={handle}
              onChanged={() => {
                conv.refresh();
                void router.invalidate();
              }}
            />
          )}
          <Side title="Labels">
            <LabelsField labels={w.labels} canEdit={writer} onSave={(labels) => update({ labels })} />
          </Side>
          <Side title="Milestone">
            <MilestoneField repo={repo.full_name} current={w.milestone} writer={writer} onPick={(milestone) => update({ milestone })} />
          </Side>
          <Side title="Priority">
            <PriorityField priority={w.priority} canEdit={writer} onSave={(priority) => update({ priority })} />
          </Side>
          <Side title="Blocked by">
            <BlockedByField work={w.id} number={w.number} repo={repo.full_name} canEdit={writer} />
          </Side>
          <Side title="Pull requests">
            {w.linked?.length ? (
              <ul className="grid gap-2">
                {w.linked.map((c) => (
                  <li key={c.id}>
                    <Link href={changeHref(repo.full_name, c.number)} className="group flex min-w-0 items-start gap-1.5 text-[12.5px] leading-snug">
                      <GitPullRequest className={`mt-px size-3.5 shrink-0 ${c.state === "landed" ? "text-muted" : "text-accent"}`} />
                      <span className="min-w-0">
                        <span className="text-fg group-hover:underline">{c.title || "Untitled"}</span> <span className="font-mono text-[11.5px] text-subtle">#{c.number}</span>
                        {c.state !== "open" && <span className="text-subtle"> · {c.state}</span>}
                      </span>
                    </Link>
                  </li>
                ))}
              </ul>
            ) : w.changes.length ? (
              <ul className="grid gap-1.5">
                {w.changes.map((id) => (
                  <li key={id}>
                    <Link href={changeHref(repo.full_name, id)} className="inline-flex items-center gap-1.5 font-mono text-[12.5px] text-accent hover:underline">
                      <GitPullRequest className="size-3.5" />
                      {id}
                    </Link>
                  </li>
                ))}
              </ul>
            ) : (
              <span className="text-subtle">None yet</span>
            )}
          </Side>
          {signedIn && (
            <Side title="Notifications">
              <MuteToggle kind="work" id={w.id} />
            </Side>
          )}
        </aside>
      </div>
    </div>
  );
}

function Side({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="text-[13px]">
      <h2 className="mb-2 text-[13px] font-semibold">{title}</h2>
      {children}
    </section>
  );
}
