import { useRouter } from "@tanstack/react-router";
import { ArrowUpRight } from "lucide-react";
import { useEffect, useState } from "react";
import { Field, useAction } from "@/components/code/shared";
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
import { useWorkspace } from "@/lib/workspace-store";
import { ConfirmHost } from "../confirm-dialog";
import { Connecting, ErrorNote, input, primary } from "../ui";
import { LeaveButton, ORG_SECTIONS, OrgSettings, VisibilityButton } from "./org-settings";
import { Empty } from "./owner-repos";

/**
 * The owner page's tabs for its own people: its projects, an org's people, and the settings.
 * Loaded only when one of them is opened, never in a reader's first load.
 */

/** Projects: an org's own projects and the canvases this owner's repositories sit on (members only; links into the app). */
export function OwnerProjects({ owner, org }: { owner: string; org: Org | null }) {
  const ws = useWorkspace();
  if (ws.status !== "ready") return <Connecting shape="lines" rows={3} label="Loading projects…" />;
  const mine = ws.projects
    .map((p) => ({ p, repos: p.resources.filter((r) => r.kind === "repo" && r.ref.split("/")[0] === owner).map((r) => r.ref) }))
    .filter((x) => (org && x.p.owner === org.id) || x.repos.length > 0);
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

/** Settings: the profile, an org's own sections, and the owner's panels (hosts, agents, tokens, review apps, billing). */
export function OwnerSettings({ owner, repos, info, org }: { owner: Owner; repos: Repo[]; info: CodeInfo; org: Org | null }) {
  const router = useRouter();
  const session = useSession();
  const [actions, setActions] = useState(false);
  // The account's plan, usage and statements live in the app (docs/billing.md): an org's, or the
  // person's own when this page is theirs.
  const billing = org ? billingPage({ org: org.name }) : session.status === "signed_in" && session.user.handle === owner.name ? billingPage("me") : null;
  const item = "flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-muted transition-colors duration-150 hover:bg-panel hover:text-fg";
  return (
    <div className="grid gap-10 lg:grid-cols-[13rem_minmax(0,1fr)]">
      {/* The public frame has no AppShell to draw roll's own "are you sure" (leave, remove). */}
      <ConfirmHost />
      <nav className="hidden text-[13px] lg:block" aria-label="Settings">
        <ul className="sticky top-[calc(var(--public-top)+2rem)] space-y-0.5">
          {[
            ["profile", "Profile"],
            ...(org ? ORG_SECTIONS.filter(([id]) => (id !== "danger" || org.role == null || org.role === "owner") && (id !== "tokens" || managesOrg(org.role))) : []),
            ...(actions ? [["github-actions", "GitHub Actions"]] : []),
            ["ci-runners", "CI runners"],
            ["review-apps", "Review apps"],
            ["billing", "Review spend"],
            ["ci-usage", "CI run time"],
          ].map(([id, label]) => (
            <li key={id}>
              <a href={`#${id}`} className={item}>
                {label}
              </a>
            </li>
          ))}
          {billing && (
            <li className="mt-2 border-t border-line pt-2">
              <Link href={billing} className={item}>
                Billing
                <ArrowUpRight className="ml-auto size-3.5 text-subtle" strokeWidth={1.5} />
              </Link>
            </li>
          )}
        </ul>
      </nav>
      <div className="min-w-0 space-y-10">
        <Profile owner={owner} org={org} />
        {org && <OrgSettings org={org} onChanged={() => void router.invalidate()} />}
        <OwnerPanels owner={owner.name} repos={repos} info={info} manages={!!org && managesOrg(org.role)} onChanged={() => router.invalidate()} onActions={setActions} />
      </div>
    </div>
  );
}

function Profile({ owner, org }: { owner: Owner; org: Org | null }) {
  const router = useRouter();
  const [form, setForm] = useState({ display_name: owner.display_name, bio: owner.bio ?? "", url: owner.url ?? "" });
  const { busy, error, run } = useAction(() => router.invalidate());
  const changed = form.display_name !== owner.display_name || form.bio !== (owner.bio ?? "") || form.url !== (owner.url ?? "");
  return (
    <section id="profile" className="scroll-mt-36">
      <h2 className="text-[15px] font-semibold tracking-[-0.02em]">Profile</h2>
      <p className="mt-1 text-[13px] text-muted">What everyone sees at the top of this page.</p>
      <form
        className="mt-4 space-y-4 rounded-xl border border-line bg-panel p-5"
        onSubmit={(e) => {
          e.preventDefault();
          void run("profile", async () => {
            await codeApi.updateOwner(owner.name, form);
            // The org's own name for itself (menus, the switcher) follows the page's.
            if (org && form.display_name.trim() && form.display_name !== org.display_name) await orgsApi.update(org.id, { display_name: form.display_name.trim() });
          });
        }}
      >
        <Field label="Name">
          <input className={`${input} w-full`} value={form.display_name} maxLength={80} onChange={(e) => setForm({ ...form, display_name: e.target.value })} />
        </Field>
        <Field label="Bio">
          <textarea className={`${input} w-full resize-y`} rows={3} value={form.bio} maxLength={300} onChange={(e) => setForm({ ...form, bio: e.target.value })} />
        </Field>
        <Field label="Link">
          <input className={`${input} w-full`} type="url" placeholder="https://" value={form.url} onChange={(e) => setForm({ ...form, url: e.target.value })} />
        </Field>
        <div className="flex justify-end">
          <button type="submit" className={primary} disabled={!changed || busy !== null}>
            {busy === "profile" ? "Saving…" : "Save profile"}
          </button>
        </div>
        <ErrorNote error={error} />
      </form>
    </section>
  );
}
