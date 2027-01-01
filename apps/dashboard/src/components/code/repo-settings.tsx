import { Gauge, GitMerge, Image, MessagesSquare, ScrollText, Server, SlidersHorizontal, Sparkles, Users, Webhook, type LucideIcon } from "lucide-react";
import { useEffect, useId, useState, type ReactNode } from "react";
import { codeApi, validRepoName, type AuditEntry, type CodeInfo, type LandMethod, type Collaborator, type LandPolicy, type Queue, type Repo, type RepoPicture, type Visibility } from "@/lib/code-api";
import { remoteHost } from "@/lib/hosts";
import { useSiteHost } from "@/lib/site";
import { useOrgs } from "@/lib/org-scope";
import { managesOrg, orgsApi, type Org } from "@/lib/orgs-api";
import { auditLabel, canManageRepo } from "@/lib/queue";
import { Picker } from "../agents/ui/picker";
import { Select } from "../agents/ui/select";
import { Portrait } from "../repo/avatar";
import { ago, btn, Confirm, Connecting, input, SaveBar } from "../ui";
import { confirmAction } from "../confirm-dialog";
import { RepoRunnersSection } from "./ci-runners";
import { CiUsagePanel } from "./ci-tab";
import { ReviewSettingsPanel } from "./review-settings";
import { LearningsPanel, ReviewerPanel } from "./reviewer-settings";
import { RemoteSheet } from "./remote-panel";
import { Segmented, Sheet, type Run } from "./shared";
import { CiStatusesPanel, WebhooksPanel } from "./webhooks";

/**
 * A repository's settings (`/owner/repo/settings`): a menu of sections on the left and one
 * section's sheets beside it, so the page is what's being set and not eleven panels in a row. Every
 * section stays mounted (an unsaved field survives a look at another section); the open one is in
 * the hash (`#landing`).
 */

const SECTIONS = [
  { id: "general", label: "General", icon: SlidersHorizontal, about: "Its name, who can read it and where it's kept." },
  { id: "collaborators", label: "Collaborators", icon: Users, about: "People and organisations outside its owner who can read or write this repository." },
  { id: "landing", label: "Landing", icon: GitMerge, about: "How a pull request gets onto the default branch." },
  { id: "reviews", label: "Reviews", icon: MessagesSquare, about: "Who has to approve a pull request before it lands." },
  { id: "reviewer", label: "roll reviewer", icon: Sparkles, about: "roll's own review of each pull request, and what it has learned here." },
  { id: "runners", label: "CI runners", icon: Server, about: "Which of the owner's own machines run this repository's checks, and when roll's runner steps in." },
  { id: "hooks", label: "Webhooks & CI", icon: Webhook, about: "The events this repository sends out, and the statuses CI sends in." },
  { id: "usage", label: "CI usage", icon: Gauge, about: "What its CI runs cost each month, check by check." },
  { id: "pictures", label: "Pictures", icon: Image, about: "The pictures pasted into its comments, who uploaded each, and what counts against its space." },
  { id: "audit", label: "Audit log", icon: ScrollText, about: "Bypasses, pauses, approvals and settings changes, newest first." },
] as const satisfies readonly { id: string; label: string; icon: LucideIcon; about: string }[];

type Section = (typeof SECTIONS)[number]["id"];

/** Two sheets side by side once the panel is wide, the first the wider. */
const pair = "grid items-start gap-4 2xl:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]";

export function SettingsTab({
  repo,
  info,
  tick,
  busy,
  run,
  onRenamed,
  onDeleted,
}: {
  repo: Repo;
  info: CodeInfo;
  tick: number;
  busy: string | null;
  run: Run;
  onRenamed: (fullName: string) => void;
  onDeleted: () => void;
}) {
  // Settings are its managers': its owner, or an org's members with admin on its repos.
  const writer = canManageRepo(info, repo);
  const sections = SECTIONS.filter((s) => (s.id !== "audit" && s.id !== "usage" && s.id !== "pictures" && s.id !== "collaborators") || writer);
  const [section, setSectionRaw] = useState<Section>("general");
  useEffect(() => {
    const h = window.location.hash.slice(1);
    // Where the page opened; the menu moves it from here on. (A section the reader can't see falls back to the first.)
    if (SECTIONS.some((s) => s.id === h)) setSectionRaw(h as Section);
  }, []);
  const setSection = (s: Section) => {
    setSectionRaw(s);
    const { pathname, search } = window.location;
    window.history.replaceState(window.history.state, "", `${pathname}${search}${s === "general" ? "" : `#${s}`}`);
  };
  const open = sections.find((s) => s.id === section) ?? sections[0];
  const shown = (id: Section) => ({ hidden: open.id !== id, className: "space-y-4" });

  return (
    <div className="grid items-start gap-x-8 gap-y-5 lg:grid-cols-[12rem_minmax(0,1fr)]">
      <nav aria-label="Settings" className="-mx-1 flex gap-0.5 overflow-x-auto scroll-fade-x px-1 [scrollbar-width:none] lg:sticky lg:top-24 lg:mx-0 lg:flex-col lg:px-0">
        {sections.map((s) => {
          const on = s.id === open.id;
          return (
            <button
              key={s.id}
              type="button"
              aria-current={on ? "page" : undefined}
              onClick={() => setSection(s.id)}
              className={`flex h-8 shrink-0 items-center gap-2.5 rounded-lg px-2.5 text-left text-[13px] transition-colors duration-150 ${
                on ? "bg-fg/[0.07] font-medium text-fg" : "text-muted hover:bg-fg/[0.04] hover:text-fg"
              }`}
            >
              <s.icon className={`size-3.5 shrink-0 ${on ? "text-fg" : "text-subtle"}`} />
              {s.label}
            </button>
          );
        })}
      </nav>

      <div className="min-w-0">
        <div className="mb-4">
          <h2 className="text-[17px] font-semibold tracking-[-0.025em]">{open.label}</h2>
          <p className="mt-0.5 text-[12.5px] text-muted">{open.about}</p>
        </div>

        <div {...shown("general")}>
          <div className={pair}>
            <GeneralSettings repo={repo} busy={busy} run={run} onRenamed={onRenamed} />
            <div className="min-w-0 space-y-4">
              <RemoteSheet repo={repo} manage={writer} onChanged={() => void run("reconnect", async () => {})} />
              {writer && <TransferSheet repo={repo} busy={busy} run={run} onMoved={onRenamed} />}
              <DeleteSheet repo={repo} busy={busy} run={run} onDeleted={onDeleted} />
            </div>
          </div>
        </div>
        <div {...shown("landing")}>
          <div className={pair}>
            <LandingSettings repo={repo} busy={busy} run={run} />
            <QueueSettings repo={repo} tick={tick} />
          </div>
        </div>
        <div {...shown("reviews")}>
          <ReviewSettingsPanel repo={repo} writer={writer} tick={tick} busy={busy} run={run} />
        </div>
        <div {...shown("reviewer")}>
          <div className={pair}>
            <ReviewerPanel repo={repo} writer={writer} tick={tick} busy={busy} run={run} />
            <LearningsPanel repo={repo} writer={writer} tick={tick} busy={busy} run={run} />
          </div>
        </div>
        <div {...shown("runners")}>
          <RepoRunnersSection repo={repo} manage={writer} />
          {writer && <CiResetSheet repo={repo} busy={busy} run={run} />}
        </div>
        <div {...shown("hooks")}>
          <WebhooksPanel repo={repo} writer={writer} busy={busy} run={run} />
          <CiStatusesPanel repo={repo} />
        </div>
        {writer && (
          <div {...shown("usage")}>
            {/* Read only once it's open: a month's usage is a query the other sections don't need. */}
            {open.id === "usage" && <CiUsagePanel owner={repo.owner} repo={repo.full_name} />}
          </div>
        )}
        {writer && (
          <div {...shown("collaborators")}>
            {open.id === "collaborators" && <CollaboratorsPanel repo={repo.full_name} />}
          </div>
        )}
        {writer && (
          <div {...shown("pictures")}>
            {open.id === "pictures" && <PicturesPanel repo={repo.full_name} />}
          </div>
        )}
        {writer && (
          <div {...shown("audit")}>
            <AuditLog repo={repo} tick={tick} />
          </div>
        )}
      </div>
    </div>
  );
}

/** The projects that let somebody in, by the names the viewer may know. */
function through({ through: ways = [] }: Collaborator): string | undefined {
  const names = ways.flatMap((w) => (w.name ? [w.name] : []));
  const rest = ways.length - names.length;
  if (rest) names.push(names.length ? (rest === 1 ? "another project" : `${rest} other projects`) : rest === 1 ? "a project you can't see" : `${rest} projects you can't see`);
  return names.length > 1 ? `${names.slice(0, -1).join(", ")} and ${names.at(-1)}` : names[0];
}

/** The day of a time in Unix seconds, with its year when that isn't this one: "Dec 3". */
function day(ts: number): string {
  const d = new Date(ts * 1000);
  return d.toLocaleDateString("en-US", { month: "short", day: "numeric", ...(d.getFullYear() !== new Date().getFullYear() && { year: "numeric" }) });
}

/** Where somebody stands. A state this page doesn't know is never shown as access. */
function standing(c: Collaborator): string {
  switch (c.state) {
    case "invited":
      return `invited${c.invited_by ? ` by ${c.invited_by}` : ""} ${ago(c.created_at)}`;
    case "accepted":
      return `since ${day(c.accepted_at ?? c.created_at)}${c.through?.length ? `, through ${through(c)}` : ""}`;
    case "paused":
      return `Paused: their role in ${through(c) ?? "its project"} gives nothing here. A higher one would.`;
    default:
      return "Access unknown. Reload the page to check.";
  }
}

/** A repo's collaborators (docs/code/collaborators.md): people outside its owner given read or
 *  write once they accept, the invitations waiting, and the organisations it's shared with. Its
 *  admins invite by name, share it with an organisation they're in, change a level and take
 *  someone off; read once the section opens. */
export function CollaboratorsPanel({ repo }: { repo: string }) {
  const [list, setList] = useState<Collaborator[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [level, setLevel] = useState<"read" | "write">("write");
  const [busy, setBusy] = useState<string | null>(null);
  const load = () =>
    codeApi.collaborators(repo).then(
      (l) => (setList(l), setError(null)),
      (e) => setError(e instanceof Error ? e.message : String(e)),
    );
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [repo]);
  const { orgs } = useOrgs();
  const shareable = orgs.filter((o) => o.role && o.name !== repo.split("/")[0] && !list?.some((c) => c.name === o.name));
  const act = async (key: string, f: () => Promise<unknown>) => {
    setBusy(key);
    setError(null);
    try {
      await f();
      await load();
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setBusy(null);
    }
  };
  const share = async (o: Org) => {
    const called = o.display_name || o.name;
    const may = level === "write" ? "read it and push to it" : "read it";
    if (await confirmAction(`Share ${repo} with ${called}? Everybody in it can ${may}, whoever joins later too. It stays where it is, and you can stop at any time.`, { action: "Share", danger: false }))
      await act(`share:${o.name}`, () => codeApi.inviteCollaborator(repo, o.name, level));
  };
  const remove = async (c: Collaborator) => {
    const what = c.kind === "org" ? `Stop sharing ${repo} with ${c.display_name || c.name}? Its people lose access at once, unless they have it another way.` : c.state === "invited" ? `Withdraw ${c.name}'s invitation?` : c.state === "paused" ? `Remove ${c.name}? They have no access to ${repo} now, and a higher role in ${through(c) ?? "its project"} won't bring it back.` : `Remove ${c.name}? They lose access to ${repo} at once.`;
    if (await confirmAction(what, { action: c.state === "invited" ? "Withdraw" : c.kind === "org" ? "Stop sharing" : "Remove", danger: true })) 
      await act(`remove:${c.name}`, () =>
        codeApi.removeCollaborator(repo, c.name).catch(async (e) => {
          // Not in just now: taken out by somebody else, or let in by a project's invite this minute and not written down yet.
          if ((e as { status?: number }).status !== 404) throw e;
          // Read first: a list that loads clears the message.
          await load();
          throw new Error(`${c.name} isn't in the list right now. If they've just accepted an invite, try again in a minute.`);
        }),
      );
  };
  if (!list && !error) return <Connecting shape="lines" rows={3} label="Loading collaborators…" />;
  return (
    <Sheet title="Collaborators">
      <form
        className="flex flex-wrap items-center gap-2 px-5 pt-4"
        onSubmit={async (e) => {
          e.preventDefault();
          const who = name.trim().replace(/^@/, "");
          if (who && (await act("invite", () => codeApi.inviteCollaborator(repo, who, level)))) setName("");
        }}
      >
        <input value={name} onChange={(e) => setName(e.target.value)} placeholder="Their roll username" aria-label="Username to invite" spellCheck={false} className={`${input} w-56 font-mono text-[12.5px]`} />
        <Segmented
          value={level}
          onChange={(v) => setLevel(v as "read" | "write")}
          options={[
            { value: "write", label: "Write" },
            { value: "read", label: "Read" },
          ]}
        />
        <button type="submit" disabled={busy !== null || !name.trim()} className={btn}>
          {busy === "invite" ? <span className="shimmer">Inviting…</span> : "Invite"}
        </button>
      </form>
      {shareable.length > 0 && (
        <div className="flex flex-wrap gap-2 px-5 pt-3">
          {shareable.map((o) => (
            <button type="button" key={o.id} disabled={busy !== null} onClick={() => void share(o)} className={`${btn} inline-flex min-w-0 items-center gap-2`}>
              <Portrait name={o.name} size={16} org />
              <span className="truncate">Everybody in {o.display_name || o.name}</span>
            </button>
          ))}
        </div>
      )}
      <p className="px-5 pt-2 text-[12px] text-subtle">A person gets the repo once they accept (from their inbox); an invitation lasts a week. An organisation gets it at once. Collaborators never change its settings.</p>
      {error && (
        <p role="alert" className="px-5 pt-2 text-[12px] text-danger">
          {error}
        </p>
      )}
      {list && list.length === 0 ? (
        <p className="px-5 py-8 text-center text-[13px] text-subtle">No collaborators yet.</p>
      ) : (
        <ul className="mt-3 divide-y divide-line border-t border-line">
          {(list ?? []).map((c) => {
            // Their handle only when it says more than their name.
            const named = !!c.display_name && c.display_name !== c.name;
            return (
              <li key={c.name} className="flex min-w-0 flex-wrap items-center gap-3 px-5 py-2.5 text-[13px]">
                <Portrait name={c.name} size={24} org={c.kind === "org"} />
                <div className="min-w-0 flex-1 max-sm:basis-[calc(100%-36px)]">
                  <p className="truncate text-fg">{c.display_name || c.name}</p>
                  <p className={`text-[12px] text-subtle ${named ? "" : "first-letter:uppercase"} ${c.state === "invited" || c.state === "accepted" ? "truncate" : ""}`}>
                    {named && <><span className="font-mono">{c.name}</span> · </>}
                    {c.kind === "org" && "everybody in it, "}
                    {standing(c)}
                  </p>
                </div>
                <div className="flex items-center gap-3 max-sm:ml-9">
                  <Segmented
                    value={c.permission}
                    onChange={(v) => void act(`level:${c.name}`, () => codeApi.inviteCollaborator(repo, c.name, v as "read" | "write"))}
                    options={[
                      { value: "write", label: "Write" },
                      { value: "read", label: "Read" },
                    ]}
                  />
                  <button type="button" disabled={busy !== null} onClick={() => void remove(c)} className={`${btn} min-h-6 hover:text-danger`}>
                    {c.state === "invited" ? "Withdraw" : c.kind === "org" ? "Stop sharing" : "Remove"}
                  </button>
                </div>
              </li>
            );
          })}
        </ul>
      )}
    </Sheet>
  );
}

const mib = (n: number) => `${(n / (1 << 20)).toFixed(n < 10 << 20 ? 1 : 0)} MiB`;

/** A repo's comment pictures (`GET …/attachments`): newest first, who uploaded each and whether
 *  something links it, for its admins to take one down; read once the section opens. */
export function PicturesPanel({ repo }: { repo: string }) {
  const [page, setPage] = useState<{ items: RepoPicture[]; linked_bytes: number; outside_bytes: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const load = (before?: string) =>
    codeApi.pictures(repo, before).then(
      (p) => setPage((was) => (before && was ? { ...p, items: [...was.items, ...p.items] } : p)),
      (e) => setError(e instanceof Error ? e.message : String(e)),
    );
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [repo]);
  const remove = async (p: RepoPicture) => {
    if (!(await confirmAction(`Delete ${p.name}? It stops showing wherever a comment links it.`))) return;
    setBusyId(p.id);
    try {
      await codeApi.deletePicture(repo, p.id);
      setPage((was) => was && { ...was, items: was.items.filter((i) => i.id !== p.id), linked_bytes: was.linked_bytes - (p.linked ? p.size : 0), outside_bytes: was.outside_bytes - (p.outside ? p.size : 0) });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusyId(null);
    }
  };
  if (error && !page) return <p className="text-[13px] text-danger">The pictures didn't load: {error}</p>;
  if (!page) return <Connecting shape="lines" rows={4} label="Loading pictures…" />;
  return (
    <Sheet title="Pictures">
      <p className="px-5 pt-4 text-[12.5px] text-muted">
        <span className="font-mono text-fg">{mib(page.linked_bytes)}</span> of 2 GiB linked from its text ·{" "}
        <span className="font-mono text-fg">{mib(page.outside_bytes)}</span> of 256 MiB from people who don't write it. A picture nothing links is deleted a week later.
      </p>
      {error && <p role="alert" className="px-5 pt-2 text-[12px] text-danger">{error}</p>}
      {page.items.length === 0 ? (
        <p className="px-5 py-8 text-center text-[13px] text-subtle">No pictures yet.</p>
      ) : (
        <ul className="mt-3 divide-y divide-line border-t border-line">
          {page.items.map((p) => (
            <li key={p.id} className="flex min-w-0 items-center gap-3 px-5 py-2.5 text-[13px]">
              <img src={p.url} alt="" loading="lazy" className="size-9 shrink-0 rounded-md border border-line object-cover" />
              <div className="min-w-0 flex-1">
                <p className="truncate text-fg">{p.name}</p>
                <p className="truncate text-[12px] text-subtle">
                  {p.by ?? "someone"} · {mib(p.size)} · {ago(p.created_at)} · {p.linked ? "linked" : "not linked"}
                  {p.outside && " · from outside"}
                </p>
              </div>
              <button type="button" disabled={busyId !== null} onClick={() => void remove(p)} className={`${btn} min-h-6 hover:text-danger`}>
                {busyId === p.id ? <span className="shimmer">Deleting…</span> : "Delete"}
              </button>
            </li>
          ))}
        </ul>
      )}
      {page.items.length > 0 && page.items.length % 100 === 0 && (
        <div className="px-5 py-3">
          <button type="button" onClick={() => void load(page.items.at(-1)?.id)} className={`${btn} min-h-6`}>
            Older
          </button>
        </div>
      )}
    </Sheet>
  );
}

/** One setting: what it is and what it does on the left, its control on the right. */
function Row({ label, hint, htmlFor, children }: { label: string; hint?: ReactNode; htmlFor?: string; children: ReactNode }) {
  return (
    <div className="grid gap-x-8 gap-y-2.5 px-5 py-4 md:grid-cols-[minmax(0,15rem)_minmax(0,1fr)]">
      <div className="min-w-0">
        <label htmlFor={htmlFor} className="text-[13px] font-medium">
          {label}
        </label>
        {hint && <p className="mt-0.5 text-[12px] leading-relaxed text-subtle">{hint}</p>}
      </div>
      <div className="min-w-0">{children}</div>
    </div>
  );
}

function GeneralSettings({ repo, busy, run, onRenamed }: { repo: Repo; busy: string | null; run: Run; onRenamed: (fullName: string) => void }) {
  const id = useId();
  const [name, setName] = useState(repo.name);
  const [description, setDescription] = useState(repo.description ?? "");
  const [visibility, setVisibility] = useState<Visibility>(repo.visibility);
  const had = (repo.topics ?? []).join(" ");
  const [topics, setTopics] = useState(had);
  // As the API keeps them: lowercase words, each once, sorted.
  const tagged = [...new Set(topics.toLowerCase().split(/[\s,]+/).filter(Boolean))].sort();
  const site = useSiteHost();
  const valid = validRepoName(name);
  const retagged = tagged.join(" ") !== [...(repo.topics ?? [])].join(" ");
  const dirty = name !== repo.name || description !== (repo.description ?? "") || visibility !== repo.visibility || retagged;
  return (
    <Sheet title="Details">
      <form
        onSubmit={async (e) => {
          e.preventDefault();
          if (!valid) return;
          const out = await run("general", () =>
            codeApi.updateRepo(repo.full_name, {
              name: name === repo.name ? undefined : name,
              description,
              visibility,
              topics: retagged ? tagged : undefined,
            }),
          );
          if (out && out.full_name !== repo.full_name) onRenamed(out.full_name);
        }}
      >
        <div className="divide-y divide-line">
          <Row
            label="Name"
            htmlFor={`${id}-name`}
            hint={name !== repo.name ? `${repo.owner}/${repo.name} will redirect to the new name.` : "Letters, digits, ., - and _."}
          >
            <div className="flex max-w-md items-center rounded-lg border border-line bg-panel transition focus-within:border-line-2">
              <span className="shrink-0 pl-2.5 font-mono text-[12px] text-subtle">{repo.owner}/</span>
              <input
                id={`${id}-name`}
                value={name}
                onChange={(e) => setName(e.target.value)}
                spellCheck={false}
                className="min-w-0 flex-1 bg-transparent py-1.5 pr-2.5 font-mono text-[12px] outline-none"
              />
            </div>
            {!valid && <p className="mt-1.5 text-[12px] text-danger">Use 1–100 letters, digits, ., - or _ (not ending in .git).</p>}
          </Row>
          <Row label="Description" htmlFor={`${id}-description`} hint="One line, shown on the repository's page and its card.">
            <input
              id={`${id}-description`}
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder="One line about this repository"
              className={`${input} w-full max-w-2xl`}
            />
          </Row>
          {repo.topics !== undefined && (
            <Row label="Topics" htmlFor={`${id}-topics`} hint="What it's about, as words apart by spaces: up to 20, letters, digits and -. They show on its page and in lists.">
              <input
                id={`${id}-topics`}
                value={topics}
                onChange={(e) => setTopics(e.target.value)}
                spellCheck={false}
                placeholder="terminal tui zig"
                className={`${input} w-full max-w-2xl font-mono text-[12px]`}
              />
            </Row>
          )}
          <Row
            label="Visibility"
            hint={visibility === "public" ? `Anyone can read it on ${site} and clone it.` : "Readable with a token only."}
          >
            <div className="max-w-xs">
              <Segmented
                value={visibility}
                options={[
                  { label: "public", value: "public" },
                  { label: "private", value: "private" },
                ]}
                onChange={setVisibility}
              />
            </div>
          </Row>
        </div>
        <div className="px-5 pb-4">
          <SaveBar
            dirty={dirty}
            invalid={!valid}
            busy={busy === "general"}
            onReset={() => {
              setName(repo.name);
              setDescription(repo.description ?? "");
              setVisibility(repo.visibility);
              setTopics(had);
            }}
          />
        </div>
      </form>
    </Sheet>
  );
}

/** `required_checks` is the old name of `queue`; the server still accepts and may echo it. */
const policyOf = (p: string): LandPolicy => (p === "post_merge" ? "post_merge" : "queue");

const POLICIES: { value: LandPolicy; title: string; hint: string }[] = [
  {
    value: "post_merge",
    title: "Land when it merges",
    hint: "A pull request lands as soon as it merges cleanly. Checks run on the branch after, and a failure opens an issue (or a revert).",
  },
  {
    value: "queue",
    title: "Merge queue",
    hint: "Every pull request is tested in a batch on top of the branch before it lands. A failing one is ejected.",
  },
];

const METHODS: { value: LandMethod; title: string; hint: string }[] = [
  { value: "rebase", title: "Rebase", hint: "its commits, as they are" },
  { value: "squash", title: "Squash", hint: "one commit, its title the message" },
];

function LandingSettings({ repo, busy, run }: { repo: Repo; busy: string | null; run: Run }) {
  const [policy, setPolicy] = useState<LandPolicy>(policyOf(repo.land_policy));
  const [parsed, setChecks] = useState<string[]>(repo.required_checks);
  const keptMethods: LandMethod[] = repo.land_methods ?? ["rebase", "squash"];
  const keptDefault: LandMethod = repo.default_land_method ?? "rebase";
  const [methods, setMethods] = useState<LandMethod[]>(keptMethods);
  const [byDefault, setByDefault] = useState<LandMethod>(keptDefault);
  const reported = useReportedChecks(repo.full_name, repo.default_branch);
  const dirty =
    policy !== policyOf(repo.land_policy) ||
    parsed.join(",") !== repo.required_checks.join(",") ||
    methods.join(",") !== keptMethods.join(",") ||
    byDefault !== keptDefault;
  return (
    <Sheet title="Policy">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          run("settings", () => codeApi.updateRepo(repo.full_name, { land_policy: policy, required_checks: parsed, land_methods: methods, default_land_method: byDefault }));
        }}
      >
        <div className="divide-y divide-line">
          <div role="radiogroup" aria-label="Policy" className="grid gap-2.5 px-5 py-4 sm:grid-cols-2">
            {POLICIES.map((p) => {
              const on = p.value === policy;
              return (
                <button
                  key={p.value}
                  type="button"
                  role="radio"
                  aria-checked={on}
                  onClick={() => setPolicy(p.value)}
                  className={`rounded-lg border p-3.5 text-left transition-colors duration-150 ${
                    on ? "border-line-3 bg-raised" : "border-line hover:bg-fg/[0.03]"
                  }`}
                >
                  <span className="flex items-center gap-2 text-[13px] font-medium">
                    <span className={`grid size-3.5 shrink-0 place-items-center rounded-full border ${on ? "border-accent" : "border-line-3"}`}>
                      {on && <span className="size-1.5 rounded-full bg-accent" />}
                    </span>
                    {p.title}
                  </span>
                  <span className="mt-1.5 block text-[12px] leading-relaxed text-subtle">{p.hint}</span>
                </button>
              );
            })}
          </div>
          <Row label="Merge methods" hint="How pull requests may land. Land uses the default unless a pull request chose the other.">
            <div className="grid max-w-md gap-1.5">
              {METHODS.map((m) => {
                const on = methods.includes(m.value);
                return (
                  <div key={m.value} className="flex items-center gap-3 text-[13px]">
                    <label className="flex min-w-0 flex-1 items-center gap-2">
                      <input
                        type="checkbox"
                        checked={on}
                        // At least one way stays (the API refuses none); the default moves to the one left.
                        disabled={on && methods.length === 1}
                        onChange={() => {
                          const next = on ? methods.filter((x) => x !== m.value) : (["rebase", "squash"] as LandMethod[]).filter((x) => x === m.value || methods.includes(x));
                          setMethods(next);
                          if (!next.includes(byDefault)) setByDefault(next[0]);
                        }}
                        className="accent-[var(--accent)]"
                      />
                      <span>
                        {m.title} <span className="text-subtle">· {m.hint}</span>
                      </span>
                    </label>
                    <button
                      type="button"
                      role="radio"
                      aria-checked={byDefault === m.value}
                      aria-label={`${m.title} by default`}
                      disabled={!on}
                      onClick={() => setByDefault(m.value)}
                      className={`min-h-6 shrink-0 rounded-md px-2 py-0.5 text-[12px] transition-colors disabled:opacity-40 ${byDefault === m.value ? "bg-fg/[0.08] text-fg" : "text-subtle hover:text-fg"}`}
                    >
                      {byDefault === m.value ? "Default" : "Make default"}
                    </button>
                  </div>
                );
              })}
            </div>
          </Row>
          <Row
            label="Required checks"
            hint={
              policy === "post_merge"
                ? "Only a merge queue waits for checks."
                : "A pull request must pass these before it's queued: roll.toml checks, or any reported over the API."
            }
          >
            <div className="max-w-md">
              <Picker
                label="Required checks"
                multiple
                value={parsed}
                onChange={setChecks}
                options={reported.map((c) => ({ id: c, label: c, hint: `reported on ${repo.default_branch}` }))}
                custom
                mono
                disabled={policy === "post_merge"}
                placeholder="test, lint"
              />
            </div>
          </Row>
        </div>
        <div className="px-5 pb-4">
          <SaveBar
            dirty={dirty}
            busy={busy === "settings"}
            onReset={() => {
              setPolicy(policyOf(repo.land_policy));
              setChecks(repo.required_checks);
              setMethods(keptMethods);
              setByDefault(keptDefault);
            }}
          />
        </div>
      </form>
    </Sheet>
  );
}

/** A read-only list of names and values. */
function Facts({ rows, mono = false }: { rows: [string, ReactNode][]; mono?: boolean }) {
  return (
    <dl className="divide-y divide-line text-[12.5px]">
      {rows.map(([k, v]) => (
        <div key={k} className="flex items-center justify-between gap-6 px-5 py-2.5">
          <dt className={`shrink-0 text-subtle ${mono ? "font-mono text-[12px]" : ""}`}>{k}</dt>
          <dd className={`min-w-0 truncate text-right ${mono ? "font-mono text-[12px]" : ""}`}>{v}</dd>
        </div>
      ))}
    </dl>
  );
}

/** The `[queue]` and `[main]` tables of roll.toml on the default branch, read-only. */
function QueueSettings({ repo, tick }: { repo: Repo; tick: number }) {
  const [queue, setQueue] = useState<Queue | null>(null);
  useEffect(() => {
    let alive = true;
    codeApi.queue(repo.full_name).then(
      (q) => alive && setQueue(q),
      () => alive && setQueue(null),
    );
    return () => {
      alive = false;
    };
  }, [repo.full_name, tick]);

  const st = queue?.settings;
  const rows: [string, string][] = st
    ? [
        ["[queue] checks", st.checks ? st.checks.join(", ") || "none" : "every [checks.*]"],
        ["[queue] batch_size", String(st.batch_size)],
        ["[queue] timeout", `${st.timeout_s}s`],
        ["[queue] require_change_checks", String(st.require_change_checks)],
        ["pull request checks", st.change_checks.join(", ") || "none"],
        ["[main] auto_revert", String(st.auto_revert)],
      ]
    : [];
  return (
    <Sheet
      title="roll.toml"
      hint="Read from the default branch, never from the pull request being landed, so a pull request can't loosen its own rules."
      aside={<span className="shrink-0 rounded-md border border-line-2 bg-raised px-1.5 py-0.5 font-mono text-[11px] text-muted">{repo.default_branch}</span>}
    >
      {st?.error && (
        <p className="mx-5 mt-4 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12px] leading-relaxed break-words text-danger">
          Couldn&apos;t read it, so the defaults apply: {st.error}
        </p>
      )}
      {st ? (
        <div className={st.error ? "mt-4 border-t border-line" : ""}>
          <Facts rows={rows} mono />
        </div>
      ) : (
        <div className="px-5 py-4">
          <Connecting shape="lines" rows={2} label="Reading roll.toml…" />
        </div>
      )}
    </Sheet>
  );
}

/**
 * Moving the repository into an org the viewer owns or administers (docs/orgs.md): its old address
 * redirects to the new one, as a rename does. Shown only when there's somewhere to move it.
 */
function TransferSheet({ repo, busy, run, onMoved }: { repo: Repo; busy: string | null; run: Run; onMoved: (fullName: string) => void }) {
  const [orgs, setOrgs] = useState<Org[] | null>(null);
  const [to, setTo] = useState("");
  const [confirming, setConfirming] = useState(false);
  useEffect(() => {
    let live = true;
    orgsApi.list().then(
      (l) => live && setOrgs(l.filter((o) => managesOrg(o.role) && o.name !== repo.owner)),
      () => live && setOrgs([]),
    );
    return () => {
      live = false;
    };
  }, [repo.owner]);
  if (!orgs?.length) return null;
  const target = to || orgs[0].name;
  return (
    <Sheet title="Transfer">
      <div className="px-5 py-4">
        {confirming ? (
          <Confirm
            word={repo.name}
            action={`Move to ${target}`}
            busy={busy === "transfer"}
            onCancel={() => setConfirming(false)}
            onConfirm={async () => {
              const moved = await run("transfer", () => codeApi.transferRepo(repo.full_name, target));
              if (moved) onMoved(moved.full_name);
            }}
          >
            Moves <span className="font-mono text-fg">{repo.full_name}</span> to <span className="font-mono text-fg">{target}/{repo.name}</span>. Its members get{" "}
            {target}&apos;s base permission; <span className="font-mono">{repo.full_name}</span> keeps redirecting.
          </Confirm>
        ) : (
          <div className="flex flex-wrap items-center gap-2">
            <p className="w-full text-[12.5px] leading-relaxed text-muted">Move it into an organisation you own or administer. Links to its old address keep working.</p>
            <Select
              label="Move to"
              value={target}
              onChange={setTo}
              options={orgs.map((o) => ({ value: o.name, label: o.name, hint: o.display_name && o.display_name !== o.name ? o.display_name : undefined, icon: <Portrait name={o.name} size={16} org /> }))}
              className="h-8 min-w-0 flex-1"
            />
            <button type="button" onClick={() => setConfirming(true)} className={`${btn} shrink-0`}>
              Transfer
            </button>
          </div>
        )}
      </div>
    </Sheet>
  );
}

/**
 * What roll CI carries between runs started again (docs/code/ci.md, "Reset it yourself"): every
 * key of the repo begins from the default branch's tree on its next run. For when something it
 * carries is wrong and no revert said so. Audited (`ci_reset`).
 */
function CiResetSheet({ repo, busy, run }: { repo: Repo; busy: string | null; run: Run }) {
  const [done, setDone] = useState(false);
  const reset = async () => {
    const sure = await confirmAction(`Start ${repo.full_name}'s CI state again? Every key begins from ${repo.default_branch}'s tree on its next run, so the next runs take longer.`, { action: "Start it again" });
    if (sure && (await run("ci-reset", () => codeApi.resetCi(repo.full_name)))) setDone(true);
  };
  return (
    <Sheet title="CI's carried state">
      <div className="flex flex-wrap items-center gap-3 px-5 py-4">
        <p className="min-w-0 flex-1 text-[12.5px] leading-relaxed text-muted">
          {done
            ? `Started again: each key's next run begins from ${repo.default_branch}'s tree.`
            : "roll CI carries what each check built from one run to the next. When something it carries is wrong, start it again here (a revert does it by itself)."}
        </p>
        <button type="button" disabled={busy === "ci-reset"} onClick={() => void reset()} className={`${btn} shrink-0`}>
          {busy === "ci-reset" ? "Starting it again…" : "Start it again…"}
        </button>
      </div>
    </Sheet>
  );
}

function DeleteSheet({ repo, busy, run, onDeleted }: { repo: Repo; busy: string | null; run: Run; onDeleted: () => void }) {
  const [deleting, setDeleting] = useState(false);
  return (
    <Sheet title="Delete repository">
      <div className="px-5 py-4">
        {deleting ? (
          <Confirm
            word={repo.name}
            action="Delete repository"
            busy={busy === "delete"}
            onCancel={() => setDeleting(false)}
            onConfirm={async () => {
              const ok = await run("delete", () => codeApi.deleteRepo(repo.full_name));
              if (ok !== undefined) onDeleted();
            }}
          >
            Deletes <span className="font-mono text-fg">{repo.name}</span>, its history, pull requests, issues and previews from
            roll.{repo.remote ? ` The repository on ${remoteHost(repo.remote)} is left as it is.` : " This can't be undone."}
          </Confirm>
        ) : (
          <div className="flex flex-wrap items-center justify-between gap-3">
            <p className="min-w-0 text-[12.5px] leading-relaxed text-muted">
              Its history, pull requests, issues and previews go with it.{repo.remote ? ` The repository on ${remoteHost(repo.remote)} stays.` : ""}
            </p>
            <button onClick={() => setDeleting(true)} className={`${btn} shrink-0 hover:border-danger/50 hover:text-danger`}>
              Delete repository
            </button>
          </div>
        )}
      </div>
    </Sheet>
  );
}

/** Bypasses, pauses and run approvals: who did what, newest first. Writers only. */
function AuditLog({ repo, tick }: { repo: Repo; tick: number }) {
  const [entries, setEntries] = useState<AuditEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let alive = true;
    codeApi.audit(repo.full_name).then(
      (a) => alive && (setEntries(a), setError(null)),
      (e) => alive && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [repo.full_name, tick]);

  return (
    <Sheet title="Audit log" aside={entries && entries.length > 0 && <span className="font-mono text-[11px] text-subtle">{entries.length}</span>}>
      {error ? (
        <p className="px-5 py-4 text-[12px] text-danger">{error}</p>
      ) : !entries ? (
        <div className="px-5 py-4 text-[12px] text-subtle">
          <Connecting shape="lines" rows={2} label="Loading…" />
        </div>
      ) : entries.length === 0 ? (
        <p className="px-5 py-6 text-[12.5px] text-subtle">Nothing yet. A bypass, a paused queue, a run approval or a settings change shows here.</p>
      ) : (
        <ul className="max-h-[36rem] divide-y divide-line overflow-y-auto">
          {entries.map((a) => (
            <li key={a.id} className="flex items-center gap-3 px-5 py-2.5 text-[13px]">
              <span className="min-w-0 flex-1 truncate">
                <span className="font-mono text-[12px]">{a.actor}</span> <span className="text-muted">{auditLabel(a.action)}</span>
                {typeof a.detail.change === "string" && <span className="font-mono text-[11px] text-subtle"> · {a.detail.change}</span>}
              </span>
              <span className="shrink-0 text-[11px] text-subtle">{ago(a.at)}</span>
            </li>
          ))}
        </ul>
      )}
    </Sheet>
  );
}

/** The checks the branch's head reported (statuses), to pick required ones from; none when that fails. */
function useReportedChecks(repo: string, branch: string): string[] {
  const [checks, setChecks] = useState<string[]>([]);
  useEffect(() => {
    let live = true;
    codeApi.statuses(repo, branch).then(
      (c) => live && setChecks([...new Set(c.statuses.map((s) => s.context))].sort()),
      () => live && setChecks([]),
    );
    return () => {
      live = false;
    };
  }, [repo, branch]);
  return checks;
}
