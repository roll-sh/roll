import { useRouter } from "@tanstack/react-router";
import { ArrowUpRight, Users } from "lucide-react";
import { useEffect, useState } from "react";
import { Field, useAction } from "@/components/code/shared";
import { OwnerPanels } from "@/components/code/owner";
import { Link } from "@/components/link";
import { Monogram } from "@/components/repo/avatar";
import { ProjectIcon } from "@/components/workspace/project-icon";
import { appHref } from "@/lib/app-path";
import { codeApi, type CodeInfo, type Owner, type Repo } from "@/lib/code-api";
import { ORG_SETTINGS, ORGS_WIRED, orgPeople, type OrgPerson } from "@/lib/orgs-seam";
import { useWorkspace } from "@/lib/workspace-store";
import { Connecting, ErrorNote, input, primary } from "../ui";
import { Empty } from "./owner-repos";

/**
 * The owner page's tabs for its own people: the projects its repos are on, an org's people, and
 * the settings. Loaded only when one of them is opened, never in a reader's first load.
 */

/** Projects: the canvases this owner's repositories sit on (members only; links into the app). */
export function OwnerProjects({ owner }: { owner: string }) {
  const ws = useWorkspace();
  if (ws.status !== "ready") return <Connecting shape="lines" rows={3} label="Loading projects…" />;
  const mine = ws.projects
    .map((p) => ({ p, repos: p.resources.filter((r) => r.kind === "repo" && r.ref.split("/")[0] === owner).map((r) => r.ref) }))
    .filter((x) => x.repos.length > 0);
  if (mine.length === 0) return <Empty>None of {owner}&apos;s repositories are on a project yet.</Empty>;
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

/** People (orgs): the members and their roles, through the organisations seam (`lib/orgs-seam.ts`). */
export function OwnerPeople({ owner }: { owner: string }) {
  const [people, setPeople] = useState<OrgPerson[] | null | undefined>(undefined);
  useEffect(() => {
    let alive = true;
    orgPeople(owner).then((p) => alive && setPeople(p), () => alive && setPeople(null));
    return () => {
      alive = false;
    };
  }, [owner]);
  if (people === undefined) return <Connecting shape="lines" rows={3} label="Loading people…" />;
  if (people === null) {
    return (
      <div className="flex flex-col items-center gap-3 rounded-xl border border-dashed border-line px-6 py-14 text-center">
        <Users className="size-5 text-subtle" />
        <h2 className="text-[15px] font-medium">People arrive with organisations</h2>
        <p className="max-w-md text-[13px] text-muted">
          An organisation&apos;s members and their roles show here once roll has organisation membership. Until then, anyone with the
          organisation&apos;s token works on its repositories.
        </p>
      </div>
    );
  }
  if (people.length === 0) return <Empty>No one is in {owner} yet.</Empty>;
  return (
    <ul className="divide-y divide-line rounded-xl border border-line bg-panel">
      {people.map((p) => (
        <li key={p.name} className="flex items-center gap-3 px-4 py-3">
          <Monogram name={p.name} size={32} />
          <span className="min-w-0 flex-1">
            <Link href={`/${p.name}`} className="block truncate text-[14px] font-medium hover:text-accent">
              {p.display_name || p.name}
            </Link>
            <span className="font-mono text-[12px] text-subtle">@{p.name}</span>
          </span>
          <span className="rounded-full border border-line px-2 py-0.5 text-[11px] text-muted">{p.role}</span>
        </li>
      ))}
    </ul>
  );
}

/** Settings: the profile, the owner's panels (hosts, agents, tokens, review apps, billing), and an org's seam. */
export function OwnerSettings({ owner, repos, info }: { owner: Owner; repos: Repo[]; info: CodeInfo }) {
  const router = useRouter();
  return (
    <div className="grid gap-10 lg:grid-cols-[13rem_minmax(0,1fr)]">
      <nav className="hidden text-[13px] lg:block" aria-label="Settings">
        <ul className="sticky top-24 space-y-0.5">
          {[
            ["profile", "Profile"],
            ...(owner.kind === "org" ? ORG_SETTINGS.map((s) => [s.id, s.label]) : []),
            ["review-apps", "Review apps"],
            ["billing", "Billing"],
          ].map(([id, label]) => (
            <li key={id}>
              <a href={`#${id}`} className="block rounded-md px-2.5 py-1.5 text-muted transition-colors duration-150 hover:bg-panel hover:text-fg">
                {label}
              </a>
            </li>
          ))}
        </ul>
      </nav>
      <div className="min-w-0 space-y-10">
        <Profile owner={owner} />
        {owner.kind === "org" && !ORGS_WIRED && <OrgSeam />}
        <OwnerPanels owner={owner.name} repos={repos} info={info} onChanged={() => router.invalidate()} />
      </div>
    </div>
  );
}

function Profile({ owner }: { owner: Owner }) {
  const router = useRouter();
  const [form, setForm] = useState({ display_name: owner.display_name, bio: owner.bio ?? "", url: owner.url ?? "" });
  const { busy, error, run } = useAction(() => router.invalidate());
  const changed = form.display_name !== owner.display_name || form.bio !== (owner.bio ?? "") || form.url !== (owner.url ?? "");
  return (
    <section id="profile" className="scroll-mt-24">
      <h2 className="text-[15px] font-semibold tracking-[-0.02em]">Profile</h2>
      <p className="mt-1 text-[13px] text-muted">What everyone sees at the top of this page.</p>
      <form
        className="mt-4 space-y-4 rounded-xl border border-line bg-panel p-5"
        onSubmit={(e) => {
          e.preventDefault();
          void run("profile", () => codeApi.updateOwner(owner.name, form));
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

/** ─── SEAM: organisations ─── The org-only sections `feat/orgs` fills in (`lib/orgs-seam.ts`). */
function OrgSeam() {
  return (
    <section className="space-y-3">
      {ORG_SETTINGS.map((s) => (
        <div key={s.id} id={s.id} className="scroll-mt-24 rounded-xl border border-dashed border-line px-5 py-4">
          <h2 className="flex items-center gap-2 text-[14px] font-medium">
            <Users className="size-4 text-subtle" />
            {s.label}
            <span className="ml-auto rounded-full border border-line px-2 py-0.5 text-[11px] font-normal text-subtle">arrives with organisations</span>
          </h2>
          <p className="mt-1.5 text-[13px] text-muted">{s.about}</p>
        </div>
      ))}
    </section>
  );
}
