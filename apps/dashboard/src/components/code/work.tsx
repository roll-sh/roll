import { Bot, ExternalLink, FileText, GitPullRequest, Milestone, Plus, X } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { FIND_FROM } from "@/lib/find";
import { parseWorkQuery, workMatches } from "@/lib/change-query";
import { useViewer } from "@/lib/viewer";
import { Link } from "@/components/link";
import { milestonesHref } from "@/components/repo/paths";
import { codeApi, type Repo, type WorkItem, type WorkState } from "@/lib/code-api";
import { HOSTS, remoteHost } from "@/lib/hosts";
import { loadIssueTemplates, type IssueTemplate, type IssueTemplates } from "@/lib/repo-templates";
import { Picker } from "../agents/ui/picker";
import { ago, btn, Connecting, input, panel, primary } from "../ui";
import { Field, formatLease, SourceBadge, useNow, type Run } from "./shared";

const COLUMNS: { state: WorkState; label: string; hint: string }[] = [
  { state: "open", label: "Open", hint: "waiting for an agent" },
  { state: "claimed", label: "Claimed", hint: "leased to an agent" },
  { state: "review", label: "Review", hint: "pull request open" },
  { state: "done", label: "Done", hint: "landed" },
];

/** A repo with nothing on its default branch has no templates to read. */
const NO_TEMPLATES: IssueTemplates = { templates: [], blank: true, links: [] };

const PRIORITIES = [
  { value: 0, label: "P0" },
  { value: 1, label: "P1" },
  { value: 2, label: "P2" },
  { value: 3, label: "P3" },
];

export function WorkTab({ repo, tick, busy, run }: { repo: Repo; tick: number; busy: string | null; run: Run }) {
  const [items, setItems] = useState<WorkItem[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [showClosed, setShowClosed] = useState(false);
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
  const closed = items?.filter((i) => i.state === "closed" && matches(i)) ?? [];

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="max-w-2xl text-[13px] text-muted">
          Agents claim the highest-priority open issue with{" "}
          <span className="font-mono text-[12px] text-fg">POST …/work/claim</span> and hold a lease while they work; an
          expired lease puts the issue back.{" "}
          {repo.remote && HOSTS[repo.remote.kind]?.issues && `Issues on ${remoteHost(repo.remote)} sync in both directions.`}
        </p>
        <span className="flex items-center gap-2">
        <Link href={milestonesHref(repo.full_name)} className={btn}>
          <Milestone className="size-3.5" strokeWidth={1.5} /> Milestones
        </Link>
        <button
          onClick={() => {
            readTemplates();
            setCreating((c) => !c);
          }}
          onPointerEnter={readTemplates}
          onFocus={readTemplates}
          className={primary}
        >
          <Plus className="size-3.5" /> New issue
        </button>
        </span>
      </div>

      {creating && (
        <NewWork
          key={repo.full_name}
          known={[...new Set((items ?? []).flatMap((i) => i.labels))].sort()}
          templates={repoTemplates}
          busy={busy === "work-create"}
          onCancel={() => setCreating(false)}
          onCreate={async (body) => {
            // A save that failed keeps the form and what was typed (the error says why).
            if (await act("work-create", () => codeApi.createWork(repo.full_name, body))) setCreating(false);
          }}
        />
      )}

      {error && <p className="text-[13px] text-danger">{error}</p>}

      {items && (items.length > FIND_FROM || find) && (
        <input
          value={find}
          onChange={(e) => setFind(e.target.value)}
          placeholder="Find an issue, or assignee:@me label: author:"
          aria-label="Find an issue"
          title="Words find titles, numbers and labels. Narrow with author:name, assignee:name, no:assignee, milestone:number, no:milestone or label:name; @me is you."
          spellCheck={false}
          className={`${input} w-full max-w-sm`}
        />
      )}

      {items === null ? (
        <div className="text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading issues…" /></div>
      ) : (
        <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
          {COLUMNS.map((col) => {
            const list = items
              .filter((i) => i.state === col.state)
              .filter(matches)
              .sort((a, b) => a.priority - b.priority || a.created_at - b.created_at);
            return (
              <section key={col.state} className={`${panel} flex min-h-40 flex-col`}>
                <div className="flex items-baseline justify-between border-b border-line px-4 py-3">
                  <h3 className="text-[13px] font-medium">{col.label}</h3>
                  <span className="font-mono text-[11px] text-subtle">{list.length}</span>
                </div>
                {list.length === 0 ? (
                  <p className="px-4 py-3 text-[12px] text-subtle">{col.hint}</p>
                ) : (
                  <ul className="max-h-[36rem] space-y-2 overflow-y-auto p-2">
                    {list.map((item) => (
                      <WorkCard key={item.id} repo={repo} item={item} now={now} busy={busy} act={act} />
                    ))}
                  </ul>
                )}
              </section>
            );
          })}
        </div>
      )}

      {closed.length > 0 && (
        <div>
          <button onClick={() => setShowClosed((s) => !s)} className="min-h-6 text-[12px] text-subtle hover:text-fg">
            {showClosed ? "Hide" : "Show"} {closed.length} closed
          </button>
          {showClosed && (
            <ul className={`${panel} rise mt-2`}>
              {closed.map((i) => (
                <li key={i.id} className="flex items-center gap-3 border-b border-line px-4 py-2 text-[13px] text-muted last:border-0">
                  <span title={i.title} className="min-w-0 flex-1 truncate">{i.title}</span>
                  <SourceBadge source={i.source} url={i.github_url} />
                  <span className="text-[11px] text-subtle">{ago(i.updated_at)}</span>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}

function WorkCard({
  repo,
  item,
  now,
  busy,
  act,
}: {
  repo: Repo;
  item: WorkItem;
  now: number;
  busy: string | null;
  act: (key: string, fn: () => Promise<unknown>) => Promise<unknown>;
}) {
  const left = item.lease_until != null ? item.lease_until - now : null;
  return (
    <li className="rise group rounded-lg border border-line bg-bg p-3">
      <div className="flex items-start gap-2">
        <span
          className={`mt-px shrink-0 font-mono text-[10px] ${item.priority === 0 ? "text-danger" : item.priority === 1 ? "text-fg" : "text-subtle"}`}
        >
          P{item.priority}
        </span>
        <Link href={`/${repo.full_name}/work/${item.number}`} className="min-w-0 flex-1 text-[13px] leading-snug outline-none hover:underline focus-visible:underline">
          {item.title}
        </Link>
      </div>
      {item.body && <p className="mt-1 line-clamp-2 text-[12px] text-subtle">{item.body}</p>}
      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        <SourceBadge source={item.source} url={item.github_url} />
        {item.labels.map((l) => (
          <span key={l} className="rounded border border-line px-1.5 py-px text-[10px] text-muted">
            {l}
          </span>
        ))}
      </div>
      {item.state === "claimed" && item.claimed_by && (
        <p className="mt-2 flex items-center gap-1.5 font-mono text-[11px] text-muted">
          <Bot className="size-3.5 text-accent" />
          <span className="truncate">{item.claimed_by}</span>
          {left != null && (
            <span className={`ml-auto shrink-0 tabular-nums ${left < 30 ? "text-danger" : "text-subtle"}`} title="Lease left">
              {formatLease(left)}
            </span>
          )}
        </p>
      )}
      {item.changes.length > 0 && (
        <p className="mt-2 flex flex-wrap items-center gap-1.5 font-mono text-[11px]">
          <GitPullRequest className="size-3.5 text-subtle" />
          {item.changes.map((c) => (
            <Link key={c} href={`/${repo.full_name}/changes/${c}`} className="text-muted hover:text-fg">
              {c}
            </Link>
          ))}
        </p>
      )}
      <div className="mt-2 flex items-center gap-1.5">
        <span className="font-mono text-[11px] text-subtle">#{item.number} · {ago(item.created_at)}</span>
        <span className="ml-auto flex gap-1 opacity-0 transition group-hover:opacity-100 focus-within:opacity-100">
          {item.state === "claimed" && (
            <button
              disabled={busy !== null}
              onClick={() => act(`release-${item.id}`, () => codeApi.release(item.id))}
              className="min-h-6 rounded px-1.5 py-0.5 text-[11px] text-subtle hover:bg-panel-2 hover:text-fg disabled:opacity-40"
            >
              Release
            </button>
          )}
          {item.state !== "done" && (
            <button
              disabled={busy !== null}
              onClick={() => act(`close-${item.id}`, () => codeApi.updateWork(item.id, { state: "closed" }))}
              className="min-h-6 min-w-6 rounded p-0.5 text-subtle hover:bg-panel-2 hover:text-fg disabled:opacity-40"
              title="Close"
              aria-label={`Close ${item.title}`}
            >
              <X className="size-3.5" />
            </button>
          )}
        </span>
      </div>
    </li>
  );
}

function NewWork({
  known,
  templates,
  busy,
  onCreate,
  onCancel,
}: {
  /** Labels the repo's work items carry now (picked first; a new one is typed). */
  known: string[];
  /** The repo's issue templates (undefined while they're read): one fills the form, several (or
   *  `config.yml`'s links) are offered first. */
  templates: IssueTemplates | undefined;
  busy: boolean;
  onCreate: (body: { title: string; body: string; labels: string[]; priority: number }) => void;
  onCancel: () => void;
}) {
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [labels, setLabels] = useState<string[]>([]);
  const [priority, setPriority] = useState(2);
  // The template the form started from ("blank": none); typing keeps what's there when templates arrive late.
  const [from, setFrom] = useState<IssueTemplate | "blank" | null>(null);
  const [touched, setTouched] = useState(false);
  const titleRef = useRef<HTMLInputElement>(null);
  const start = (t: IssueTemplate | "blank") => {
    setFrom(t);
    setTitle(t === "blank" ? "" : t.title);
    setBody(t === "blank" ? "" : t.body);
    setLabels(t === "blank" ? [] : t.labels);
    // The caret after a template's title prefix ("[Bug]: "), ready to type.
    requestAnimationFrame(() => {
      const el = titleRef.current;
      if (!el) return;
      el.focus();
      el.setSelectionRange(el.value.length, el.value.length);
    });
  };
  const options: (IssueTemplate | "blank")[] = templates ? [...templates.templates, ...(templates.blank ? (["blank"] as const) : [])] : [];
  // GitHub's chooser: more than one way to start, or links elsewhere to show.
  const chooser = !!templates && (options.length > 1 || templates.links.length > 0);
  useEffect(() => {
    if (from || touched || !templates || chooser) return;
    start(options[0] ?? "blank");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [templates]);
  const choosing = chooser && !from && !touched;
  const heading = useId();

  if (choosing) {
    const row = "flex w-full flex-col items-start gap-0.5 rounded-lg px-3 py-2 text-left transition-colors hover:bg-fg/[0.04]";
    return (
      <section aria-labelledby={heading} className={`${panel} rise p-2`}>
        <p id={heading} className="px-3 pt-2 pb-1.5 text-[12px] text-muted">
          Start from one of the repo's templates
        </p>
        <ul aria-labelledby={heading}>
          {options.map((t, n) => (
            <li key={t === "blank" ? "" : t.path}>
              {/* Focus lands on the first choice: the chooser can replace a form that just had it. */}
              <button type="button" autoFocus={n === 0} onClick={() => start(t)} className={row}>
                <span className="text-[13px] text-fg">{t === "blank" ? "Blank issue" : t.name}</span>
                <span className="text-[12px] text-muted">{t === "blank" ? "Start with an empty title and description" : t.about || t.path}</span>
              </button>
            </li>
          ))}
          {templates.links.map((l) => (
            <li key={l.url}>
              <a href={l.url} target="_blank" rel="noopener noreferrer" className={row}>
                <span className="flex items-center gap-1.5 text-[13px] text-fg">
                  {l.name} <ExternalLink className="size-3.5 text-subtle" strokeWidth={1.5} />
                </span>
                {l.about && <span className="text-[12px] text-muted">{l.about}</span>}
              </a>
            </li>
          ))}
        </ul>
        <div className="px-3 pt-1 pb-2">
          <button type="button" onClick={onCancel} className={btn}>
            Cancel
          </button>
        </div>
      </section>
    );
  }

  const edit = <T,>(set: (v: T) => void) => (v: T) => {
    setTouched(true);
    set(v);
  };
  return (
    <form
      className={`${panel} rise space-y-3 p-5`}
      onSubmit={(e) => {
        e.preventDefault();
        if (!title.trim()) return;
        onCreate({
          title: title.trim(),
          body,
          labels,
          priority,
        });
      }}
    >
      {from && from !== "blank" && (
        <p className="flex flex-wrap items-center gap-x-2 gap-y-1 text-[12px] text-muted">
          <FileText className="size-3.5" strokeWidth={1.5} />
          <span title={from.path}>{from.name}</span>
          {!touched && (chooser || templates?.blank) && (
            <button type="button" onClick={() => (chooser ? setFrom(null) : start("blank"))} className="rounded px-1 text-accent hover:underline">
              {chooser ? "Choose another" : "Start blank"}
            </button>
          )}
        </p>
      )}
      <input
        ref={titleRef}
        autoFocus
        value={title}
        onChange={(e) => edit(setTitle)(e.target.value)}
        placeholder="What needs doing?"
        className={`${input} w-full`}
      />
      <textarea
        value={body}
        onChange={(e) => edit(setBody)(e.target.value)}
        placeholder="Context for the agent: acceptance criteria, files, links…"
        rows={4}
        className={`${input} w-full resize-y`}
      />
      <div className="grid gap-3 sm:grid-cols-[minmax(0,2fr)_minmax(0,1fr)]">
        <Field label="Labels" hint="agents can claim by label; type a new one to add it">
          <Picker label="Labels" multiple value={labels} onChange={edit(setLabels)} options={[...new Set([...known, ...labels])].map((l) => ({ id: l, label: l, icon: "label" }))} custom placeholder="bug, frontend" recents="code/work-labels" />
        </Field>
        <Field label="Priority">
          <select value={priority} onChange={(e) => setPriority(Number(e.target.value))} className={`${input} w-full`}>
            {PRIORITIES.map((p) => (
              <option key={p.value} value={p.value}>
                {p.label}
              </option>
            ))}
          </select>
        </Field>
      </div>
      <div className="flex gap-2">
        <button type="submit" disabled={busy || !title.trim()} className={primary}>
          {busy ? <span className="shimmer">Creating…</span> : "Create"}
        </button>
        <button type="button" onClick={onCancel} className={btn}>
          Cancel
        </button>
      </div>
    </form>
  );
}
