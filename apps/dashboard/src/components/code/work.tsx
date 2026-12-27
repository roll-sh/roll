import { ChevronDown, CircleDot, Ellipsis, GitPullRequest, Milestone, Plus, Search } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { FIND_FROM } from "@/lib/find";
import { parseWorkQuery, workMatches } from "@/lib/change-query";
import { useViewer } from "@/lib/viewer";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { listFind, listHead, listRow } from "@/components/repo/list-look";
import { milestonesHref } from "@/components/repo/paths";
import { codeApi, type Repo, type WorkItem, type WorkState } from "@/lib/code-api";
import { HOSTS, remoteHost } from "@/lib/hosts";
import { loadIssueTemplates, type IssueTemplates } from "@/lib/repo-templates";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../agents/ui/menu";
import { ago, btn, Connecting, primary } from "../ui";
import { NewIssue } from "./new-issue";
import { formatLease, SourceBadge, useNow, type Run } from "./shared";
import { LabelName, labelLook } from "./label-marks";
import { PriorityMark, StateIcon } from "./work-marks";

/** What's being done first, then what waits. What's done is folded away at the end. */
const GROUPS: { state: WorkState; label: string }[] = [
  { state: "claimed", label: "In progress" },
  { state: "review", label: "In review" },
  { state: "open", label: "To do" },
];
/** So many are shown of what's finished. */
const FINISHED = 30;

/** A repo with nothing on its default branch has no templates to read. */
const NO_TEMPLATES: IssueTemplates = { templates: [], blank: true, links: [] };

export function WorkTab({ repo, tick, busy, run }: { repo: Repo; tick: number; busy: string | null; run: Run }) {
  const [items, setItems] = useState<WorkItem[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [finished, showFinished] = useState(false);
  const [version, setVersion] = useState(0);
  const now = useNow();
  // The repo's issue templates, read once the New issue button is near (hover, focus or a click).
  // Kept per repo: a read that lands after the page moved to another repo files itself under its own.
  const [templates, setTemplates] = useState<Record<string, IssueTemplates>>({});
  const asked = useRef(new Set<string>());
  const readTemplates = () => {
    const name = repo.full_name;
    if (!repo.default_branch || asked.current.has(name)) return;
    asked.current.add(name);
    void loadIssueTemplates(name, repo.default_branch).then((t) => setTemplates((m) => ({ ...m, [name]: t })));
  };
  const repoTemplates = repo.default_branch ? templates[repo.full_name] : NO_TEMPLATES;
  // A half-written issue belongs to the repo it was started in.
  useEffect(() => setCreating(false), [repo.full_name]);

  useEffect(() => {
    let alive = true;
    // What's in flight in the board's order, and the newest finished ones (past 500 items the
    // oldest of every state was what one ask brought).
    Promise.all([codeApi.work(repo.full_name, { state: "open,claimed,review" }), codeApi.work(repo.full_name, { state: "done,closed", limit: 200 })]).then(
      ([active, finished]) => alive && (setItems([...active, ...finished]), setError(null)),
      (e) => alive && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [repo.full_name, tick, version]);

  /** Runs it, reads the list again, and answers what it returned (undefined when it failed). */
  const act = async <T,>(key: string, fn: () => Promise<T>) => {
    const out = await run(key, fn);
    setVersion((v) => v + 1);
    return out;
  };

  const [find, setFind] = useState("");
  // The box reads GitHub's qualifiers too (`assignee:@me label:bug no:assignee`), on what's here.
  const viewer = useViewer();
  const me = viewer.status === "signed_in" ? viewer.handle : null;
  const query = parseWorkQuery(find);
  const matches = (i: WorkItem) => workMatches(i, query, me);
  const all = items?.filter(matches) ?? [];
  const over = all.filter((i) => i.state === "done" || i.state === "closed").sort((a, b) => b.updated_at - a.updated_at);
  const none = items?.length === 0;
  const from = repo.remote && HOSTS[repo.remote.kind]?.issues ? remoteHost(repo.remote) : null;
  const make = (
    <button
      onClick={() => {
        readTemplates();
        setCreating(true);
      }}
      onPointerEnter={readTemplates}
      onFocus={readTemplates}
      className={`${primary} h-8`}
    >
      <Plus className="size-3.5" /> New issue
    </button>
  );

  return (
    <div className="space-y-4">
      {!none && (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
          <h2 className="text-[15px] font-semibold tracking-[-0.02em]">{items ? `${items.length - items.filter((i) => i.state === "done" || i.state === "closed").length} open` : "Issues"}</h2>
          {from && <span className="text-[12.5px] text-muted">The same as on {from}</span>}
          <span className="ml-auto flex flex-wrap items-center gap-2 max-sm:contents">
            {items && (items.length > FIND_FROM || find) && (
              <label className="relative flex items-center max-sm:order-last max-sm:w-full">
                <Search aria-hidden className="pointer-events-none absolute left-2.5 size-3.5 text-subtle" strokeWidth={1.5} />
                <input
                  type="search"
                  value={find}
                  onChange={(e) => setFind(e.target.value)}
                  placeholder="Find an issue"
                  aria-label="Find an issue"
                  title="Words find titles, numbers and labels. Narrow with author:name, assignee:name, no:assignee, milestone:number, no:milestone or label:name; @me is you."
                  spellCheck={false}
                  className={`${listFind} w-56 max-w-full pl-8 max-sm:w-full`}
                />
              </label>
            )}
            <Link href={milestonesHref(repo.full_name)} className={`${btn} h-8 max-sm:ml-auto`}>
              <Milestone className="size-3.5" strokeWidth={1.5} /> Milestones
            </Link>
            {make}
          </span>
        </div>
      )}

      <NewIssue
        key={repo.full_name}
        open={creating}
        name={repo.name}
        known={[...new Set((items ?? []).flatMap((i) => i.labels))].sort()}
        templates={repoTemplates}
        busy={busy === "work-create"}
        onClose={() => setCreating(false)}
        // One that failed keeps what was typed (the error says why).
        onCreate={async (body) => !!(await act("work-create", () => codeApi.createWork(repo.full_name, body)))}
      />

      {error && <p className="text-[13px] text-danger">{error}</p>}

      {items === null ? (
        !error && <div className="text-[13px] text-subtle"><Connecting shape="lines" rows={4} label="Loading issues…" /></div>
      ) : none ? (
        <div className="mx-auto flex max-w-md flex-col items-center px-4 py-[12vh] text-center">
          <CircleDot className="size-6 text-subtle" strokeWidth={1.5} />
          <h2 className="mt-4 text-[17px] font-semibold tracking-[-0.025em]">Nothing to do yet</h2>
          <p className="mt-2 text-[13.5px] text-muted">Write down a bug, an idea or a task. You, a teammate or one of your bots can pick it up, and it closes itself once the work lands.</p>
          <div className="mt-5 flex gap-2">
            {make}
            <Link href={milestonesHref(repo.full_name)} className={`${btn} h-8`}>
              <Milestone className="size-3.5" strokeWidth={1.5} /> Milestones
            </Link>
          </div>
        </div>
      ) : (
        <>
          {find && !all.length && <p className="py-10 text-center text-[13px] text-muted">No issue matches “{find}”.</p>}
          {!find && all.length === over.length && <p className="py-10 text-center text-[13px] text-muted">Everything is done.</p>}
          {GROUPS.map((g) => {
            const list = all.filter((i) => i.state === g.state).sort((a, b) => a.priority - b.priority || a.created_at - b.created_at);
            return (
              list.length > 0 && (
                <section key={g.state} aria-label={g.label}>
                  <h3 className={listHead}>
                    <StateIcon state={g.state} /> {g.label} <span className="font-normal text-subtle tabular-nums">{list.length}</span>
                  </h3>
                  <ul className="py-1">
                    {list.map((item) => (
                      <WorkRow key={item.id} repo={repo} item={item} now={now} busy={busy} act={act} label={(l) => setFind(`label:${/\s/.test(l) ? `"${l}"` : l}`)} />
                    ))}
                  </ul>
                </section>
              )
            );
          })}
          {over.length > 0 && (
            <section aria-label="Finished">
              <button aria-expanded={finished} onClick={() => showFinished((s) => !s)} className={`${listHead} w-full transition-colors hover:bg-fg/[0.055]`}>
                <StateIcon state="done" /> Finished <span className="font-normal text-subtle tabular-nums">{over.length}</span>
                <ChevronDown className={`ml-auto size-4 text-subtle transition-transform duration-200 motion-reduce:transition-none ${finished ? "rotate-180" : ""}`} />
              </button>
              {finished && (
                <ul className="rise py-1">
                  {over.slice(0, FINISHED).map((i) => (
                    <li key={i.id} className={`${listRow} text-[13px] text-muted`}>
                      <span title={i.state === "done" ? "Done" : "Closed"} className="flex">
                        <StateIcon state={i.state} />
                      </span>
                      <span className={ref}>#{i.number}</span>
                      <Link href={`/${repo.full_name}/work/${i.number}`} title={i.title} className="min-w-0 truncate outline-none hover:text-fg focus-visible:underline">
                        {i.title}
                      </Link>
                      {i.source !== "native" && <SourceBadge source={i.source} url={i.github_url} />}
                      <span className="ml-auto shrink-0 text-[12px] text-subtle">{ago(i.updated_at)}</span>
                    </li>
                  ))}
                </ul>
              )}
              {finished && over.length > FINISHED && <p className="mt-2 text-[12.5px] text-muted">The last {FINISHED}. Find an older one by its title.</p>}
            </section>
          )}
        </>
      )}
    </div>
  );
}

const ref = "w-10 shrink-0 text-[12.5px] text-subtle tabular-nums max-sm:hidden";

function WorkRow({
  repo,
  item,
  now,
  busy,
  act,
  label,
}: {
  repo: Repo;
  item: WorkItem;
  now: number;
  busy: string | null;
  act: (key: string, fn: () => Promise<unknown>) => Promise<unknown>;
  /** Shows only those with it. */
  label: (l: string) => void;
}) {
  const left = item.lease_until != null ? item.lease_until - now : null;
  const who = item.claimed_by ?? item.delegate?.name ?? item.assignee?.name;
  const pulls = item.linked?.map((c) => ({ ref: String(c.number), says: `#${c.number}`, title: c.title })) ?? item.changes.map((c) => ({ ref: c, says: "Pull request", title: undefined }));
  return (
    <li className={`group relative ${listRow} has-data-popup-open:bg-fg/[0.035]`}>
      <PriorityMark priority={item.priority} />
      <span className={ref}>#{item.number}</span>
      {/* The whole row opens it; what else can be pressed stands on top. */}
      <Link href={`/${repo.full_name}/work/${item.number}`} title={item.title} className="min-w-0 flex-1 truncate text-[13.5px] font-medium outline-none after:absolute after:inset-0 after:rounded-lg focus-visible:underline">
        {item.title}
      </Link>
      {!!item.blocked && <span className="shrink-0 text-[12.5px] text-danger max-md:hidden">{item.blocked === 1 ? "Waits on another issue" : `Waits on ${item.blocked} issues`}</span>}
      {pulls.map((c) => (
        <Link key={c.ref} href={`/${repo.full_name}/changes/${c.ref}`} title={c.title} className="relative z-10 inline-flex min-h-6 shrink-0 items-center gap-1 text-[12.5px] text-muted tabular-nums hover:text-fg max-md:hidden">
          <GitPullRequest className="size-3.5" strokeWidth={1.5} /> {c.says}
        </Link>
      ))}
      <span className="relative z-10 flex shrink-0 gap-1.5 max-md:hidden">
        {item.source !== "native" && <SourceBadge source={item.source} url={item.github_url} />}
        {item.labels.map((l) => (
          <button key={l} onClick={() => label(l)} title={`Only ${l}`} className={`${labelLook} transition-colors hover:border-line-3 hover:text-fg`}>
            <LabelName name={l} />
          </button>
        ))}
      </span>
      <span
        className="grid size-5 shrink-0 place-items-center"
        title={who ? (item.state === "claimed" ? `${who} is on it.${left != null && left > 0 ? ` Without a sign of life it goes back to To do in ${formatLease(left)}.` : ""}` : who) : "Nobody yet"}
      >
        {who ? <Portrait name={who} size={20} /> : <span aria-hidden className="size-4.5 rounded-full border border-dashed border-line-3" />}
      </span>
      <span className="relative flex h-7 w-14 shrink-0 items-center justify-end max-sm:w-7">
      {/* When it was opened; its menu takes that place under the pointer. */}
      <span title={`Opened ${ago(item.created_at)}`} className="text-[12.5px] text-subtle transition-opacity group-focus-within:opacity-0 group-hover:opacity-0 group-has-data-popup-open:opacity-0 max-sm:hidden pointer-coarse:hidden">
        {ago(item.created_at)}
      </span>
      <Menu>
        <MenuTrigger aria-label={`More for ${item.title}`} disabled={busy !== null} className="absolute -right-1.5 z-10 grid size-7 shrink-0 place-items-center rounded-md text-subtle opacity-0 outline-none transition-[opacity,color,background-color] group-hover:opacity-100 hover:bg-fg/[0.06] hover:text-fg group-focus-within:opacity-100 data-popup-open:opacity-100 pointer-coarse:opacity-100">
          <Ellipsis className="size-4" strokeWidth={1.5} />
        </MenuTrigger>
        <MenuPopup align="end">
          {item.state === "claimed" && <MenuItem onClick={() => act(`release-${item.id}`, () => codeApi.release(item.id))}>Put back, for somebody else</MenuItem>}
          <MenuItem onClick={() => act(`close-${item.id}`, () => codeApi.updateWork(item.id, { state: "closed" }))}>Close</MenuItem>
        </MenuPopup>
      </Menu>
      </span>
    </li>
  );
}
