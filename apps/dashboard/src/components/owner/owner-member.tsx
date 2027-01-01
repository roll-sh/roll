import { useLocation, useRouter } from "@tanstack/react-router";
import { ArrowUpRight, Building2, ChartNoAxesColumn, CirclePlay, CreditCard, GitBranch, KeyRound, Link2, MessageSquareCode, Network, PencilLine, ShieldCheck, UserRound, Users, type LucideIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useAction } from "@/components/code/shared";
import { OwnerPanels } from "@/components/code/owner";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { ProjectIcon } from "@/components/workspace/project-icon";
import { useSession } from "@/lib/accounts-session";
import { appHref } from "@/lib/app-path";
import { billingPage } from "@/lib/billing-api";
import { codeApi, type CodeInfo, type Owner, type Repo } from "@/lib/code-api";
import { managesOrg, orgsApi, type Org, type OrgMember } from "@/lib/orgs-api";
import { orgPeople } from "@/lib/orgs-seam";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { useWorkspace } from "@/lib/workspace-store";
import { ConfirmHost } from "../confirm-dialog";
import { Connecting, ErrorNote, primary } from "../ui";
import { LeaveButton, OrgSettings, VisibilityButton } from "./org-settings";
import { Empty } from "./owner-repos";
import "./owner-settings.css";

/**
 * The owner page's tabs for its own people: its projects, an org's people, and the settings.
 * Loaded only when one of them is opened, never in a reader's first load.
 */

/** How a project that isn't the org's own got into it. */
const sharedBy = (p: WorkspaceProject, org: Org | null) => {
  const s = p.shared_with?.find((x) => x.id === org?.id);
  return s && (s.by ? `Shared by ${s.by}` : "Shared");
};

/** Projects: an org's own projects, those shared with it and the canvases this owner's repositories sit on (members only; links into the app). */
export function OwnerProjects({ owner, org }: { owner: string; org: Org | null }) {
  const ws = useWorkspace();
  if (ws.status !== "ready") return <Connecting shape="lines" rows={3} label="Loading projects…" />;
  const mine = ws.projects
    .map((p) => ({ p, repos: p.resources.filter((r) => r.kind === "repo" && r.ref.split("/")[0] === owner).map((r) => r.ref) }))
    .filter((x) => (org && (x.p.owner === org.id || !!sharedBy(x.p, org))) || x.repos.length > 0);
  if (mine.length === 0) return <Empty>{org ? `${owner} has no projects yet.` : `None of ${owner}'s repositories are on a project yet.`}</Empty>;
  return (
    <ul className="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
      {mine.map(({ p, repos }) => (
        <li key={p.id}>
          <Link
            href={appHref(`/projects/${p.id}`)}
            className="group flex h-full min-w-0 flex-col rounded-xl border border-line bg-panel p-4 transition-colors duration-150 hover:border-line-2"
          >
            <span className="flex min-w-0 items-center gap-2.5">
              <ProjectIcon project={p} className="size-6" />
              <span className="truncate text-[14.5px] font-semibold tracking-[-0.02em]">{p.name}</span>
              <ArrowUpRight className="ml-auto size-4 shrink-0 text-subtle transition-colors duration-150 group-hover:text-fg" />
            </span>
            {p.description && <span className="mt-1.5 line-clamp-2 text-[13px] text-muted">{p.description}</span>}
            {sharedBy(p, org) && <span className="mt-1.5 text-[12.5px] text-subtle">{sharedBy(p, org)}</span>}
            <span className="mt-3 flex flex-wrap gap-1.5">
              {repos.map((r) => (
                <span key={r} className="rounded-full border border-line px-2 py-0.5 font-mono text-[11px] text-muted">
                  {r.split("/")[1]}
                </span>
              ))}
            </span>
          </Link>
        </li>
      ))}
    </ul>
  );
}

/** People (orgs, members only): the members and their roles; the viewer's own row can leave. */
export function OwnerPeople({ org }: { org: Org }) {
  const session = useSession();
  const me = session.status === "signed_in" ? session.user.id : null;
  const [people, setPeople] = useState<OrgMember[] | null | undefined>(undefined);
  useEffect(() => {
    let alive = true;
    orgPeople(org.id).then(
      (p) => alive && setPeople(p),
      () => alive && setPeople(null),
    );
    return () => {
      alive = false;
    };
  }, [org.id]);
  if (people === undefined) return <Connecting shape="lines" rows={3} label="Loading people…" />;
  if (people === null) return <Empty>Couldn&apos;t load {org.name}&apos;s people. Reload to try again.</Empty>;
  return (
    <div className="space-y-3">
      <ConfirmHost />
      <p className="text-[13px] text-muted">
        {people.length} {people.length === 1 ? "person" : "people"} in {org.display_name || org.name}.
        {managesOrg(org.role) && (
          <>
            {" "}
            <Link href="?tab=settings#members" className="text-accent hover:underline">
              Manage members
            </Link>
          </>
        )}
      </p>
      <ul className="divide-y divide-line rounded-xl border border-line bg-panel">
        {people.map((p) => (
          <li key={p.user} className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3">
            <Portrait name={p.handle} size={32} />
            {/* Room for the name before the role and Leave: they wrap under it on a phone. */}
            <span className="min-w-0 flex-1 basis-36">
              <Link href={`/${p.handle}`} title={p.handle} className="block truncate text-[14px] leading-6 font-medium hover:text-accent">
                {p.handle}
                {p.user === me && <span className="ml-1.5 text-[12px] font-normal text-subtle">you</span>}
              </Link>
              <span className="font-mono text-[12px] text-subtle">@{p.handle}</span>
            </span>
            <span className="rounded-full border border-line px-2 py-0.5 text-[11px] text-muted">{p.role}</span>
            {p.user === me && <VisibilityButton org={org} member={p} onChanged={(m) => setPeople((all) => all?.map((x) => (x.user === m.user ? { ...x, public: m.public } : x)))} />}
            {p.user === me && <LeaveButton org={org} onlyOwner={p.role === "owner" && people.filter((x) => x.role === "owner").length === 1} />}
          </li>
        ))}
      </ul>
    </div>
  );
}

type Place = { id: string; title: string; icon: LucideIcon; says: string; /** What it holds, as older links name it. */ holds?: string[]; /** A gap above it in the list. */ gap?: boolean };

const places = (owner: string, org: Org | null): Place[] => [
  { id: "profile", title: "Profile", icon: org ? Building2 : UserRound, says: org ? `What everyone sees of ${owner}. Click anything to change it.` : "What everyone sees of you. Click anything to change it." },
  ...(org
    ? [
        { id: "people", title: "People", icon: Users, says: `Who is in ${owner}, and who is invited.`, holds: ["members", "invites"] },
        { id: "permissions", title: "Permissions", icon: ShieldCheck, says: "What every member can do before anything else is given to them.", holds: ["base", "groups"] },
        { id: "affiliated", title: "Affiliated organisations", icon: Network, says: `Organisations that belong together. Each keeps its own name, page and people.` },
      ]
    : []),
  { id: "git", title: "Git hosts", icon: GitBranch, says: "Where repositories come from, and where roll keeps a copy of them.", gap: true },
  { id: "agents", title: "Agents and tokens", icon: KeyRound, says: `Let an agent, a script or git work as ${owner}.`, holds: ["tokens"] },
  { id: "ci", title: "CI", icon: CirclePlay, says: "Your own computers that run checks and GitHub Actions.", holds: ["ci-runners"] },
  { id: "review-apps", title: "Review apps", icon: MessageSquareCode, says: "Other reviewers that read every pull request here." },
  { id: "spending", title: "Reviews and CI spending", icon: ChartNoAxesColumn, says: "What roll's reviewer and CI used this month, and the most they may cost.", holds: ["billing", "ci-usage", "org-billing"], gap: true },
  ...(org ? [{ id: "more", title: org.role == null || org.role === "owner" ? "Rename or delete" : "Rename", icon: PencilLine, says: org.role == null || org.role === "owner" ? `Change ${owner}'s address, or delete it for good.` : `Change ${owner}'s address.`, holds: ["rename", "danger"], gap: true }] : []),
];

/**
 * Settings: a list of places and one of them open, named in the address (`#ci`; a link to something a
 * place holds, as `#ci-runners`, opens that place). The profile is edited as it looks.
 */
export function OwnerSettings({ owner, repos, info, org }: { owner: Owner; repos: Repo[]; info: CodeInfo; org: Org | null }) {
  const router = useRouter();
  const session = useSession();
  const hash = useLocation({ select: (l) => l.hash });
  // The account's plan, usage and statements live in the app (docs/billing.md): an org's, or the
  // person's own when this page is theirs.
  const billing = org ? billingPage({ org: org.name }) : session.status === "signed_in" && session.user.handle === owner.name ? billingPage("me") : null;
  const all = places(owner.name, org);
  const at = all.find((p) => p.id === hash || p.holds?.includes(hash)) ?? all[0];
  // On a phone the list is one row that scrolls: the open place is in sight.
  const list = useRef<HTMLElement>(null);
  useEffect(() => {
    const nav = list.current;
    const row = nav?.querySelector<HTMLElement>('[aria-current="page"]');
    if (nav && row) nav.scrollLeft += row.getBoundingClientRect().left - nav.getBoundingClientRect().left - (nav.clientWidth - row.offsetWidth) / 2;
  }, [at.id]);
  return (
    <div className="os">
      {/* The public frame has no AppShell to draw roll's own "are you sure" (leave, remove). */}
      <ConfirmHost />
      <nav ref={list} className="os-nav" aria-label="Settings">
        {all.map((p) => (
          <Link key={p.id} href={`/${owner.name}?tab=settings#${p.id}`} activeOptions={{ includeHash: true }} aria-current={p === at ? "page" : undefined} data-gap={p.gap || undefined}>
            <p.icon /> {p.title}
          </Link>
        ))}
        {billing && (
          <Link href={billing}>
            <CreditCard /> Billing <ArrowUpRight className="os-out" />
          </Link>
        )}
      </nav>
      <div className="os-place" key={at.id} data-place={at.id}>
        <header>
          <h1>{at.title}</h1>
          <p>{at.says}</p>
        </header>
        {at.id === "profile" ? (
          <Profile owner={owner} org={org} />
        ) : (
          <div className="os-body">
            {org && <OrgSettings org={org} place={at.id} onChanged={() => void router.invalidate()} />}
            <OwnerPanels owner={owner.name} repos={repos} info={info} manages={!!org && managesOrg(org.role)} place={at.id} onChanged={() => router.invalidate()} />
          </div>
        )}
      </div>
    </div>
  );
}

/** The top of the page as everyone sees it, written on in place. */
function Profile({ owner, org }: { owner: Owner; org: Org | null }) {
  const router = useRouter();
  const was = { display_name: owner.display_name, bio: owner.bio ?? "", url: owner.url ?? "" };
  const [form, setForm] = useState(was);
  const { busy, error, run } = useAction(() => router.invalidate());
  const changed = form.display_name !== was.display_name || form.bio !== was.bio || form.url !== was.url;
  const left = 300 - form.bio.length;
  return (
    <form
      className="os-card"
      onSubmit={(e) => {
        e.preventDefault();
        if (!changed) return;
        void run("profile", async () => {
          await codeApi.updateOwner(owner.name, form);
          // The org's own name for itself (menus, its space) follows the page's.
          if (org && form.display_name.trim() && form.display_name !== org.display_name) await orgsApi.update(org.id, { display_name: form.display_name.trim() });
        });
      }}
    >
      <Portrait name={owner.name} size={148} org={!!org} className="os-face" />
      <div className="os-lines">
        <input className="os-name" aria-label="Name" placeholder={owner.name} value={form.display_name} maxLength={80} spellCheck={false} autoComplete="off" onChange={(e) => setForm({ ...form, display_name: e.target.value })} />
        <p className="os-handle">{owner.name}</p>
        <div className="os-bio">
          <textarea aria-label="Bio" placeholder={org ? `What ${owner.name} makes` : "What you make, in a line or two"} rows={2} value={form.bio} maxLength={300} onChange={(e) => setForm({ ...form, bio: e.target.value })} />
          {left <= 60 && <span>{left} left</span>}
        </div>
        <label className="os-link">
          <Link2 />
          <input type="url" aria-label="Link" placeholder="https://" value={form.url} autoComplete="off" onChange={(e) => setForm({ ...form, url: e.target.value })} />
        </label>
        <div className="os-save" data-shown={changed || undefined} inert={!changed}>
          <button type="submit" className={primary} disabled={busy !== null}>
            {busy === "profile" ? "Saving…" : "Save"}
          </button>
          <button type="button" className="os-undo" onClick={() => setForm(was)} disabled={busy !== null}>
            Undo
          </button>
        </div>
        <ErrorNote error={error} />
      </div>
    </form>
  );
}
