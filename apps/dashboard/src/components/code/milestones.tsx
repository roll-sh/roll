import { CircleCheck, CircleDot, GitMerge, GitPullRequest, GitPullRequestClosed, Milestone as MilestoneIcon } from "lucide-react";
import { useNavigate, useSearch } from "@tanstack/react-router";
import { useCallback, useEffect, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { Link } from "@/components/link";
import { changeHref, milestoneHref, milestonesHref, workHref } from "@/components/repo/paths";
import { Connecting } from "@/components/loading";
import { btn, input, primary } from "@/components/ui";
import { codeApi, type Change, type Milestone, type MilestoneInput, type Repo, type WorkItem } from "@/lib/code-api";
import { canChange, useViewer } from "@/lib/viewer";
import { ago } from "@/lib/time";
import { Markdown } from "./markdown";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** How far along a milestone is: its finished issues and pull requests over all of them. */
export function progress(m: Milestone): { done: number; total: number; pct: number } {
  const done = m.closed_issues + m.closed_changes;
  const total = done + m.open_issues + m.open_changes;
  return { done, total, pct: total ? Math.round((done / total) * 100) : 0 };
}

/** When it's due, as a person reads it: "Due by Jan 31, 2027", "Past due by 3 days" (an open
 *  one only), "No due date". `today` is a `YYYY-MM-DD` day. */
export function dueText(m: Pick<Milestone, "due_on" | "state">, today: string): { text: string; late: boolean } {
  if (!m.due_on) return { text: "No due date", late: false };
  const day = new Date(`${m.due_on}T00:00:00Z`);
  const shown = day.toLocaleDateString("en-US", { month: "short", day: "numeric", year: "numeric", timeZone: "UTC" });
  if (m.state === "open" && m.due_on < today) {
    const days = Math.round((Date.parse(`${today}T00:00:00Z`) - day.getTime()) / 86_400_000);
    return { text: `Past due by ${days} day${days === 1 ? "" : "s"}`, late: true };
  }
  return { text: `Due by ${shown}`, late: false };
}

/** Today where the viewer is, `YYYY-MM-DD` (a milestone due today isn't past due west of UTC). */
const todayHere = () => new Date().toLocaleDateString("en-CA");

function Progress({ m }: { m: Milestone }) {
  const p = progress(m);
  return (
    <div className="space-y-1.5">
      <div className="h-1.5 overflow-hidden rounded-full bg-line" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={p.pct} aria-label={`${m.title} progress`}>
        <div className="h-full rounded-full bg-fg/70 transition-[width] duration-300 ease-out motion-reduce:transition-none" style={{ width: `${p.pct}%` }} />
      </div>
      <p className="text-[12px] text-muted">
        <span className="font-mono text-fg">{p.pct}%</span> complete · <span className="font-mono">{m.open_issues + m.open_changes}</span> open ·{" "}
        <span className="font-mono">{p.done}</span> closed
      </p>
    </div>
  );
}

/** A repo's milestones (GitHub's Milestones page): open or closed ones, each with how far along it
 *  is; its writers make, edit, close, reopen and delete them. */
export function MilestonesList({ repo, closed, writer }: { repo: string; closed: boolean; writer: boolean }) {
  const [list, setList] = useState<Milestone[] | null>(null);
  const [counts, setCounts] = useState<{ open: number; closed: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(() => {
    setError(null);
    codeApi.milestones(repo, "all").then(
      (all) => {
        setCounts({ open: all.filter((m) => m.state === "open").length, closed: all.filter((m) => m.state === "closed").length });
        setList(all.filter((m) => m.state === (closed ? "closed" : "open")));
      },
      (e) => setError(errorText(e)),
    );
  }, [repo, closed]);
  useEffect(load, [load]);
  const today = todayHere();
  const tab = (on: boolean) => `inline-flex items-center gap-1.5 text-[13px] ${on ? "font-medium text-fg" : "text-muted hover:text-fg"}`;
  return (
    <div className="mx-auto max-w-4xl space-y-5">
      <div className="flex flex-wrap items-center gap-3">
        <h1 className="text-[20px] font-semibold tracking-[-0.04em]">Milestones</h1>
        {writer && (
          <Link href={milestoneHref(repo, "new")} className={`${primary} ml-auto`}>
            New milestone
          </Link>
        )}
      </div>
      <div className="overflow-hidden rounded-xl border border-line bg-panel">
        <nav className="flex items-center gap-4 border-b border-line px-4 py-2.5" aria-label="Milestones by state">
          <Link href={milestonesHref(repo)} className={tab(!closed)} aria-current={!closed ? "page" : undefined}>
            <MilestoneIcon className="size-3.5" strokeWidth={1.5} /> {counts ? <span className="font-mono">{counts.open}</span> : null} Open
          </Link>
          <Link href={milestonesHref(repo, true)} className={tab(closed)} aria-current={closed ? "page" : undefined}>
            <CircleCheck className="size-3.5" strokeWidth={1.5} /> {counts ? <span className="font-mono">{counts.closed}</span> : null} Closed
          </Link>
        </nav>
        {error ? (
          <p role="alert" className="px-4 py-6 text-[13px] text-danger">
            The milestones didn't load: {error}{" "}
            <button type="button" onClick={load} className="text-accent hover:underline">
              Try again
            </button>
          </p>
        ) : list === null ? (
          <div className="px-4 py-5">
            <Connecting shape="lines" rows={3} label="Loading milestones…" />
          </div>
        ) : list.length === 0 ? (
          <div className="px-6 py-12 text-center">
            <p className="text-[15px] font-medium">{closed ? "No closed milestones." : "No open milestones."}</p>
            <p className="mt-1.5 text-[13px] text-muted">A milestone gathers issues and pull requests toward one goal, with a due date and how far along it is.</p>
          </div>
        ) : (
          <ul className="divide-y divide-line">
            {list.map((m) => (
              <li key={m.number}>
                <MilestoneRow repo={repo} m={m} today={today} writer={writer} onChanged={load} />
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}

function MilestoneRow({ repo, m, today, writer, onChanged }: { repo: string; m: Milestone; today: string; writer: boolean; onChanged: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const due = dueText(m, today);
  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
      onChanged();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const remove = async () => {
    if (await confirmAction(`Delete the ${m.title} milestone? Its issues and pull requests stay, in no milestone.`)) await act(() => codeApi.deleteMilestone(repo, m.number));
  };
  const action = "text-[12.5px] text-muted transition-colors hover:text-fg disabled:opacity-40";
  return (
    <div className="grid gap-4 px-4 py-4 sm:grid-cols-[minmax(0,1fr)_16rem]">
      <div className="min-w-0 space-y-1">
        <Link href={milestoneHref(repo, m.number)} className="text-[15px] font-semibold tracking-[-0.02em] hover:underline">
          {m.title}
        </Link>
        <p className={`text-[12.5px] ${due.late ? "text-danger" : "text-muted"}`}>
          {m.state === "closed" && m.closed_at ? `Closed ${ago(m.closed_at, Date.now() / 1000)}` : due.text}
        </p>
        {m.description && <p className="line-clamp-2 text-[13px] text-muted">{m.description}</p>}
      </div>
      <div className="space-y-2">
        <Progress m={m} />
        {writer && (
          <div className="flex flex-wrap gap-3">
            <Link href={`${milestoneHref(repo, m.number)}?edit=1`} className={action}>
              Edit
            </Link>
            <button type="button" disabled={busy} onClick={() => act(() => codeApi.updateMilestone(repo, m.number, { state: m.state === "open" ? "closed" : "open" }))} className={action}>
              {m.state === "open" ? "Close" : "Reopen"}
            </button>
            <button type="button" disabled={busy} onClick={() => void remove()} className={`${action} hover:text-danger`}>
              Delete
            </button>
          </div>
        )}
        {error && (
          <p role="alert" className="text-[12px] text-danger">
            {error}
          </p>
        )}
      </div>
    </div>
  );
}

/** A milestone's title, due day and description: a new one, or one being edited. */
export function MilestoneForm({ repo, initial, onSaved, onCancel }: { repo: string; initial?: Milestone; onSaved: (m: Milestone) => void; onCancel: () => void }) {
  const [title, setTitle] = useState(initial?.title ?? "");
  const [due, setDue] = useState(initial?.due_on ?? "");
  const [description, setDescription] = useState(initial?.description ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const save = async () => {
    setBusy(true);
    setError(null);
    const body: MilestoneInput & { title: string } = { title: title.trim(), description, due_on: due || null };
    try {
      onSaved(initial ? await codeApi.updateMilestone(repo, initial.number, body) : await codeApi.createMilestone(repo, body));
    } catch (e) {
      setError(errorText(e));
      setBusy(false);
    }
  };
  return (
    <form
      className="space-y-4 rounded-xl border border-line bg-panel p-5"
      onSubmit={(e) => {
        e.preventDefault();
        if (title.trim() && !busy) void save();
      }}
    >
      <label className="block space-y-1.5">
        <span className="text-[12.5px] font-medium">Title</span>
        <input value={title} onChange={(e) => setTitle(e.target.value)} maxLength={255} required autoFocus className={`${input} w-full`} placeholder="v1.0" />
      </label>
      <label className="block space-y-1.5">
        <span className="text-[12.5px] font-medium">
          Due date <span className="font-normal text-subtle">(optional)</span>
        </span>
        <input type="date" value={due} onChange={(e) => setDue(e.target.value)} className={`${input} w-44 font-mono`} />
      </label>
      <label className="block space-y-1.5">
        <span className="text-[12.5px] font-medium">
          Description <span className="font-normal text-subtle">(optional)</span>
        </span>
        <textarea value={description} onChange={(e) => setDescription(e.target.value)} rows={5} maxLength={10_000} className={`${input} w-full resize-y`} />
      </label>
      {error && (
        <p role="alert" className="text-[12.5px] text-danger">
          {error}
        </p>
      )}
      <div className="flex justify-end gap-2">
        <button type="button" onClick={onCancel} className={btn}>
          Cancel
        </button>
        <button type="submit" disabled={busy || !title.trim()} className={primary}>
          {busy ? <span className="shimmer">Saving…</span> : initial ? "Save changes" : "Create milestone"}
        </button>
      </div>
    </form>
  );
}

/** One milestone (GitHub's milestone page): how far along it is, and its issues and pull requests,
 *  open ones first. */
export function MilestoneView({ repo, number, writer, editing, onEdit }: { repo: string; number: number; writer: boolean; editing: boolean; onEdit: (on: boolean) => void }) {
  const [m, setM] = useState<Milestone | null>(null);
  const [items, setItems] = useState<{ work: WorkItem[]; changes: Change[] } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [missing, setMissing] = useState(false);
  const load = useCallback(() => {
    setError(null);
    codeApi.milestone(repo, number).then(setM, (e) => ((e as { status?: number }).status === 404 ? setMissing(true) : setError(errorText(e))));
    const milestone = String(number);
    Promise.all([codeApi.work(repo, { milestone, limit: 500 }), codeApi.changes(repo, undefined, { milestone })]).then(
      ([work, changes]) => setItems({ work, changes }),
      (e) => setError(errorText(e)),
    );
  }, [repo, number]);
  useEffect(load, [load]);
  if (missing) {
    return (
      <div className="mx-auto max-w-md py-16 text-center">
        <h2 className="text-[18px] font-semibold tracking-[-0.03em]">There's no milestone {number} here</h2>
        <Link href={milestonesHref(repo)} className="mt-4 inline-block text-[13px] text-accent hover:underline">
          All milestones
        </Link>
      </div>
    );
  }
  if (error) {
    return (
      <p role="alert" className="mx-auto max-w-4xl text-[13px] text-danger">
        This milestone didn't load: {error}
      </p>
    );
  }
  if (!m) return <div className="mx-auto max-w-4xl"><Connecting shape="lines" rows={4} label="Loading the milestone…" /></div>;
  if (editing && writer) {
    return (
      <div className="mx-auto max-w-3xl space-y-4">
        <h1 className="text-[20px] font-semibold tracking-[-0.04em]">Edit milestone</h1>
        <MilestoneForm
          repo={repo}
          initial={m}
          onCancel={() => onEdit(false)}
          onSaved={(saved) => {
            setM(saved);
            onEdit(false);
          }}
        />
      </div>
    );
  }
  const due = dueText(m, todayHere());
  const rows = [
    ...(items?.work ?? []).map((w) => ({ key: w.id, open: w.state !== "done" && w.state !== "closed", kind: "work" as const, w })),
    ...(items?.changes ?? []).map((c) => ({ key: c.id, open: c.state !== "landed" && c.state !== "closed", kind: "change" as const, c })),
  ].sort((a, b) => Number(b.open) - Number(a.open));
  return (
    <div className="mx-auto max-w-4xl space-y-6">
      <Link href={milestonesHref(repo)} className="text-[13px] text-muted hover:text-fg">
        ← All milestones
      </Link>
      <header className="space-y-3">
        <div className="flex flex-wrap items-start gap-3">
          <h1 className="text-[24px] leading-tight font-semibold tracking-[-0.04em]">{m.title}</h1>
          {m.state === "closed" && <span className="mt-1.5 rounded-full border border-line px-2 py-0.5 text-[11.5px] text-muted">Closed</span>}
          {writer && (
            <button type="button" onClick={() => onEdit(true)} className={`${btn} ml-auto`}>
              Edit
            </button>
          )}
        </div>
        <p className={`text-[13px] ${due.late ? "text-danger" : "text-muted"}`}>{due.text}</p>
        <div className="max-w-sm">
          <Progress m={m} />
        </div>
        {m.description && (
          <div className="text-[14px]">
            <Markdown repo={repo} source={m.description} />
          </div>
        )}
      </header>
      <section className="overflow-hidden rounded-xl border border-line bg-panel">
        {items === null ? (
          <div className="px-4 py-5">
            <Connecting shape="lines" rows={3} label="Loading its issues and pull requests…" />
          </div>
        ) : rows.length === 0 ? (
          <p className="px-4 py-8 text-center text-[13px] text-muted">No issues or pull requests in this milestone yet. Add one from its sidebar.</p>
        ) : (
          <ul className="divide-y divide-line">
            {rows.map((r) =>
              r.kind === "work" ? (
                <li key={r.key}>
                  <Link href={workHref(repo, r.w.number)} className="group flex min-w-0 items-center gap-2.5 px-4 py-2.5 text-[13.5px]">
                    {r.open ? <CircleDot className="size-4 shrink-0 text-accent" strokeWidth={1.5} /> : <CircleCheck className="size-4 shrink-0 text-muted" strokeWidth={1.5} />}
                    <span className="min-w-0 truncate group-hover:underline">{r.w.title}</span>
                    <span className="shrink-0 font-mono text-[12px] text-subtle">#{r.w.number}</span>
                  </Link>
                </li>
              ) : (
                <li key={r.key}>
                  <Link href={changeHref(repo, r.c.number)} className="group flex min-w-0 items-center gap-2.5 px-4 py-2.5 text-[13.5px]">
                    {r.c.state === "landed" ? (
                      <GitMerge className="size-4 shrink-0 text-muted" strokeWidth={1.5} />
                    ) : r.c.state === "closed" ? (
                      <GitPullRequestClosed className="size-4 shrink-0 text-muted" strokeWidth={1.5} />
                    ) : (
                      <GitPullRequest className="size-4 shrink-0 text-accent" strokeWidth={1.5} />
                    )}
                    <span className="min-w-0 truncate group-hover:underline">{r.c.title || "Untitled"}</span>
                    <span className="shrink-0 font-mono text-[12px] text-subtle">#{r.c.number}</span>
                  </Link>
                </li>
              ),
            )}
          </ul>
        )}
      </section>
    </div>
  );
}

/** The milestones pages by their address after `milestones/` (`rest`): "" the list, "new" the
 *  form, a number one milestone; anything else isn't a page. */
export function MilestonesPage({ repo, rest }: { repo: Repo; rest: string }) {
  const search = useSearch({ strict: false }) as { state?: unknown; edit?: unknown };
  const navigate = useNavigate();
  const writer = canChange(useViewer(), repo);
  const full = repo.full_name;
  if (!rest) return <MilestonesList repo={full} closed={search.state === "closed"} writer={writer} />;
  if (rest === "new") {
    return (
      <div className="mx-auto max-w-3xl space-y-4">
        <h1 className="text-[20px] font-semibold tracking-[-0.04em]">New milestone</h1>
        {writer ? (
          <MilestoneForm repo={full} onCancel={() => void navigate({ href: milestonesHref(full) })} onSaved={(m) => void navigate({ href: milestoneHref(full, m.number) })} />
        ) : (
          <p className="text-[13.5px] text-muted">Milestones are made by the people who write to {repo.name}.</p>
        )}
      </div>
    );
  }
  if (!/^\d+$/.test(rest)) {
    return (
      <div className="mx-auto max-w-md py-16 text-center">
        <h2 className="text-[18px] font-semibold tracking-[-0.03em]">There's no such milestones page</h2>
        <Link href={milestonesHref(full)} className="mt-4 inline-block text-[13px] text-accent hover:underline">
          All milestones
        </Link>
      </div>
    );
  }
  const number = Number(rest);
  const edit = search.edit;
  return (
    <MilestoneView
      key={number}
      repo={full}
      number={number}
      writer={writer}
      editing={edit === 1 || edit === "1" || edit === true}
      onEdit={(on) => void navigate({ href: on ? `${milestoneHref(full, number)}?edit=1` : milestoneHref(full, number), replace: true })}
    />
  );
}
