import { LoadFailed } from "../loading";
import { useNavigate } from "@tanstack/react-router";
import { Eye, EyeOff, Link2, Mail, RotateCw, Trash2, Unlink, UserMinus, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import { Field, Segmented, useAction } from "@/components/code/shared";
import { Link } from "@/components/link";
import { Select } from "@/components/agents/ui/select";
import { Portrait } from "@/components/repo/avatar";
import { useSession } from "@/lib/accounts-session";
import { appHref } from "@/lib/app-path";
import {
  BASE_PROJECT_ROLES,
  BASE_REPO_PERMISSIONS,
  coversOrgRole,
  grantableOrgRoles,
  managesOrg,
  ORG_GROUP_ROLES,
  orgsApi,
  type BaseProjectRole,
  type BaseRepoPermission,
  type Org,
  type OrgGroup,
  type OrgGroupRole,
  type OrgInvite,
  type OrgMember,
  type OrgRole,
} from "@/lib/orgs-api";
import { loadOrgs } from "@/lib/org-scope";
import { confirmAction } from "../confirm-dialog";
import { whenOpened } from "../lazy-dialogs";
import { NameHint, useOwnerName } from "../code/names";
import { NameProof } from "../orgs/name-proof";
import { btn, Connecting, CopyButton, danger, ErrorNote, input, primary, useCopy } from "../ui";
import { useSiteHost } from "@/lib/site";
import { workspaceApi, type Group } from "@/lib/workspace-api";
import { AffiliatedOrgs } from "./affiliated";
import { OrgTokens } from "./org-tokens";
import type { Goes } from "./out-of-org";

const OutOfOrg = whenOpened(() => import("./out-of-org").then((m) => m.OutOfOrg), ({ who }) => who !== null);

const day = (ms: number) => new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric" });
/** A role picker's trigger: as tall as the row's buttons, wide enough for "member". */
const ROLE_SELECT = "h-8 w-32";
const ROLE_HINT: Record<OrgRole, string> = { owner: "everything", admin: "manages", member: "base permissions" };
const roleOptions = (roles: OrgRole[]) => roles.map((r) => ({ value: r, label: r, hint: ROLE_HINT[r] }));

/** `brief`: in the organisation's sheet, where the title says enough. */
function Section({ id, title, lead, brief = false, children }: { id: string; title: string; lead: string; brief?: boolean; children: React.ReactNode }) {
  if (brief)
    return (
      <section aria-label={title}>
        <h3 className="mb-2.5 text-[13px] font-medium">{title}</h3>
        {children}
      </section>
    );
  return (
    <section id={id} className="scroll-mt-36">
      <h2 className="text-[15px] font-semibold tracking-[-0.02em]">{title}</h2>
      <p className="mt-1 text-[13px] text-muted">{lead}</p>
      <div className="mt-4">{children}</div>
    </section>
  );
}

/**
 * An org's own settings for its owners and admins (docs/orgs.md): members and their roles, invites,
 * the base permissions, renaming and deleting it. What each control offers is what the API allows
 * the viewer's role, so a refusal is rare; the API decides either way.
 */
export function OrgSettings({ org, onChanged, place }: { org: Org; onChanged: () => void; /** Which place of the settings: its sections only (`OwnerSettings`). */ place: string }) {
  const [members, setMembers] = useState<OrgMember[] | null>(null);
  const [invites, setInvites] = useState<OrgInvite[] | null>(null);
  // A members read that failed says so with Retry, never an empty list ("No member matches").
  const [membersError, setMembersError] = useState<string | null>(null);
  const reload = useCallback(async () => {
    const [m, i] = await Promise.all([orgsApi.members(org.id), orgsApi.invites(org.id).catch(() => [] as OrgInvite[])]);
    setMembers(m);
    setInvites(i);
    setMembersError(null);
  }, [org.id]);
  const load = useCallback(() => void reload().catch((e: unknown) => setMembersError(e instanceof Error ? e.message : String(e))), [reload]);
  useEffect(load, [load]);

  return (
    <>
      {place === "people" && (
        <>
          {members === null && membersError ? <LoadFailed what={`${org.name}'s members`} error={membersError} onRetry={() => (setMembersError(null), load())} className="mb-8" /> : <Members org={org} members={members} reload={reload} />}
          <Invitations org={org} invites={invites} reload={reload} />
        </>
      )}
      {place === "permissions" && (
        <>
          <BasePermissions org={org} onChanged={onChanged} />
          <GroupLinks org={org} reloadMembers={reload} />
        </>
      )}
      {place === "affiliated" && <AffiliatedOrgs org={org} />}
      {place === "agents" && managesOrg(org.role) && <OrgTokens org={org} />}
      {place === "more" && (
        <>
          <Rename org={org} />
          {(org.role == null || org.role === "owner") && <DeleteOrg org={org} />}
        </>
      )}
    </>
  );
}

/** Members with their roles: a role changes up to the viewer's own, and nobody past it is touched. */
export function Members({ org, members, reload, brief }: { org: Org; members: OrgMember[] | null; reload: () => Promise<void>; brief?: boolean }) {
  const session = useSession();
  const me = session.status === "signed_in" ? session.user.id : null;
  const { busy, error, run } = useAction(reload);
  const grantable = grantableOrgRoles(org.role);
  const [goes, setGoes] = useState<OrgMember | null>(null);
  // A long list narrows as a name, an email or a role is typed (GitHub's and Linear's member search).
  const [find, setFind] = useState("");
  const q = find.trim().toLowerCase().replace(/^@/, "");
  const shown = members && q ? members.filter((m) => m.handle.toLowerCase().includes(q) || (m.email ?? "").toLowerCase().includes(q) || m.role === q) : members;
  return (
    <Section brief={brief} id="members" title={brief ? "People" : "Members"} lead={`Owners and admins manage ${org.name}; members get what Permissions gives everyone.`}>
      {members !== null && members.length > 8 && (
        <input
          type="search"
          value={find}
          onChange={(e) => setFind(e.target.value)}
          placeholder={`Find among ${members.length} members`}
          aria-label="Find a member"
          className="mb-3 h-8 w-full max-w-xs rounded-lg border border-line-2 bg-panel px-2.5 text-[13px] outline-none placeholder:text-subtle focus:border-accent/60"
        />
      )}
      {members === null || shown === null ? (
        <Connecting shape="lines" rows={3} label="Loading members…" />
      ) : shown.length === 0 ? (
        <p className="rounded-xl border border-line bg-panel px-4 py-3 text-[13px] text-muted">No member matches &ldquo;{find.trim()}&rdquo;.</p>
      ) : (
        <ul className="divide-y divide-line rounded-xl border border-line bg-panel">
          {shown.map((m) => {
            const mine = m.user === me;
            const may = !mine && coversOrgRole(org.role, m.role);
            // Kept in by a linked group or the org this one is affiliated with: they leave there (the API's 403 `managed`).
            const kept = (m.via ?? []).length > 0;
            // What they're given here can only be more than they have there.
            const roles = grantable.filter((r) => (m.via ?? []).every((v) => coversOrgRole(r, v.role) || r === v.role));
            return (
              <li key={m.user} className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3">
                <Portrait name={m.handle} size={30} />
                <span className="min-w-0 flex-1">
                  <Link href={`/${m.handle}`} title={m.handle} className="block truncate text-[14px] leading-6 font-medium hover:text-accent">
                    {m.handle}
                    {mine && <span className="ml-1.5 text-[12px] font-normal text-subtle">you</span>}
                  </Link>
                  <span title={m.inactive ? undefined : (m.email ?? undefined)} className="block truncate font-mono text-[12px] text-subtle">{m.inactive ? "can't sign in" : (m.email ?? `@${m.handle}`)}</span>
                  {kept && (
                    <span className="block truncate text-[12px] text-muted">
                      via {m.via!.map((v) => v.name).join(", ")}
                      {m.direct ? " and invited" : ""}
                    </span>
                  )}
                </span>
                {may && roles.length > 1 ? (
                  <Select
                    label={`${m.handle}'s role`}
                    value={m.role}
                    disabled={busy !== null}
                    onChange={(r) => r !== m.role && void run(`role:${m.user}`, () => orgsApi.setRole(org.id, m.user, r))}
                    options={roleOptions(roles)}
                    className={ROLE_SELECT}
                  />
                ) : (
                  <span className="rounded-full border border-line px-2 py-0.5 text-[11.5px] text-muted">{m.role}</span>
                )}
                {may && !kept && (
                  <button
                    type="button"
                    aria-label={`Remove ${m.handle}`}
                    title={`Remove ${m.handle}`}
                    disabled={busy !== null}
                    onClick={() => setGoes(m)}
                    className="grid size-8 place-items-center rounded-lg text-subtle transition-colors hover:bg-fg/[0.05] hover:text-danger disabled:opacity-40"
                  >
                    <UserMinus className="size-4" strokeWidth={1.5} />
                  </button>
                )}
                {mine && <VisibilityButton org={org} member={m} onChanged={() => void reload()} />}
                {mine && !kept && <LeaveButton org={org} onlyOwner={m.role === "owner" && members.filter((x) => x.role === "owner").length === 1} />}
              </li>
            );
          })}
        </ul>
      )}
      <ErrorNote error={error} />
      <OutOfOrg org={org} who={goes} close={() => setGoes(null)} out={() => run("out", async () => {})} />
    </Section>
  );
}

/**
 * Whether the viewer's own membership shows on the org's page: theirs to choose, private at first.
 * Members always see each other; this is what everyone else sees.
 */
export function VisibilityButton({ org, member, onChanged }: { org: Org; member: OrgMember; onChanged: (m: OrgMember) => void }) {
  const [busy, setBusy] = useState(false);
  if (member.public === undefined) return null;
  const shown = member.public;
  const name = org.display_name || org.name;
  return (
    <button
      type="button"
      aria-pressed={shown}
      disabled={busy}
      title={shown ? `Everyone sees you on ${name}'s page. Press to keep it to its members.` : `Only ${name}'s members see you're in it. Press to show it on its page.`}
      className={btn}
      onClick={async () => {
        setBusy(true);
        try {
          onChanged(await orgsApi.setPublic(org.id, !shown));
        } catch {
          // Unchanged: the button still says what it is.
        } finally {
          setBusy(false);
        }
      }}
    >
      {shown ? <Eye className="size-3.5" strokeWidth={1.5} /> : <EyeOff className="size-3.5" strokeWidth={1.5} />}
      {shown ? "Public" : "Private"}
    </button>
  );
}

/** Leaving the org, asked first: any member but its only owner, who's told what to do instead (the API refuses with 409 too). */
export function LeaveButton({ org, onlyOwner }: { org: Org; onlyOwner: boolean }) {
  const navigate = useNavigate();
  const [goes, setGoes] = useState<Goes | null>(null);
  if (onlyOwner) return <span className="text-[12px] text-subtle">Make another owner to leave</span>;
  return (
    <>
      <button type="button" className={btn} onClick={() => setGoes({ user: "me", handle: "", me: true })}>
        Leave
      </button>
      <OutOfOrg
        org={org}
        who={goes}
        close={() => setGoes(null)}
        out={async () => {
          await loadOrgs();
          navigate({ href: `/${org.name}` });
        }}
      />
    </>
  );
}

/** Inviting by handle or email, and the invites still waiting: resend (a fresh link) or revoke. */
export function Invitations({ org, invites, reload, brief }: { org: Org; invites: OrgInvite[] | null; reload: () => Promise<void>; brief?: boolean }) {
  const grantable = grantableOrgRoles(org.role);
  const [who, setWho] = useState("");
  const [role, setRole] = useState<OrgRole>("member");
  const [link, setLink] = useState<{ to: string; url: string; mailed?: boolean } | null>(null);
  const { copied, copy } = useCopy();
  const { busy, error, run } = useAction(reload);
  const target = who.trim().replace(/^@/, "");
  const by = (w: string): { handle: string } | { email: string } => (w.includes("@") ? { email: w } : { handle: w });
  const send = async (w: string, r: OrgRole) => {
    const made = await orgsApi.invite(org.id, by(w), r);
    setLink({ to: w, url: made.url, mailed: made.mailed });
  };
  return (
    <Section brief={brief} id="invites" title={brief ? "Invite people" : "Invitations"} lead="Invite someone by their handle or email address. The link works once, for them only, for 7 days.">
      <form
        className="flex flex-wrap items-end gap-2 rounded-xl border border-line bg-panel p-4"
        onSubmit={(e) => {
          e.preventDefault();
          if (!target) return;
          void run("invite", () => send(target, role)).then(() => setWho(""));
        }}
      >
        <Field label="Handle or email">
          <input className={`${input} h-8 w-64 max-w-full`} value={who} onChange={(e) => setWho(e.target.value)} placeholder="grace or grace@example.com" spellCheck={false} autoComplete="off" />
        </Field>
        {/* Not a <label>: a press on its text would open the list and close it again. */}
        <div className="flex min-w-0 flex-col items-start gap-1">
          <span className="block text-[11px] text-subtle">Role</span>
          <Select label="Role" value={role} onChange={setRole} options={roleOptions(grantable)} className={ROLE_SELECT} />
        </div>
        <button type="submit" className={`${primary} h-8`} disabled={!target || busy !== null}>
          <Mail className="size-3.5" strokeWidth={1.5} /> {busy === "invite" ? "Inviting…" : "Invite"}
        </button>
      </form>
      {link && (
        <div className="rise mt-3 rounded-xl border border-line bg-panel px-4 py-3 text-[13px]">
          <p className="text-muted">
            Invited <span className="text-fg">{link.to}</span>.{" "}
            {link.mailed === undefined && !link.to.includes("@")
              ? "We mail it to them, at most twice a day. You can also send the link yourself. It shows only now:"
              : link.mailed === undefined
              ? "They're emailed when they have an account (someone without one needs an invite to roll from its admins first); this link shows only now:"
              : `${link.mailed ? "We've sent it to them. You can also send the link yourself." : "Send this link yourself."} It shows only now:`}
          </p>
          <p className="mt-2 flex items-center gap-2 rounded-lg border border-line bg-bg px-2.5 py-1.5 font-mono text-[12px]">
            <span className="min-w-0 flex-1 break-all">{link.url}</span>
            <CopyButton id="invite" text={link.url} copied={copied} onCopy={copy} />
          </p>
        </div>
      )}
      <ErrorNote error={error} />
      {invites && invites.length > 0 && (
        <ul className="mt-3 divide-y divide-line rounded-xl border border-line bg-panel">
          {invites.map((i) => {
            const w = i.handle ?? i.email ?? "";
            return (
              <li key={i.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3 text-[13px]">
                {/* On a phone, the whole address above its buttons (beside them it was cut). */}
                <span className="min-w-0 flex-1 max-sm:basis-full">
                  <span title={w} className="block truncate font-medium">
                    {w}
                  </span>
                  <span className="block text-[12px] text-muted">
                    as {i.role} · <span className="font-mono text-subtle">until {day(i.expires_at)}</span>
                  </span>
                </span>
                {coversOrgRole(org.role, i.role) && (
                  <span className="flex gap-2">
                    <button
                      type="button"
                      className={btn}
                      disabled={busy !== null}
                      title="A fresh link; the old one stops working"
                      onClick={() =>
                        void run(`resend:${i.id}`, async () => {
                          const again = await orgsApi.resendInvite(org.id, i.id);
                          setLink({ to: w, url: again.url, mailed: again.mailed });
                        })
                      }
                    >
                      <RotateCw className="size-3.5" strokeWidth={1.5} /> {busy === `resend:${i.id}` ? "Resending…" : "Resend"}
                    </button>
                    <button type="button" aria-label={`Revoke ${w}'s invite`} className={btn} disabled={busy !== null} onClick={() => void run(`revoke:${i.id}`, () => orgsApi.revokeInvite(org.id, i.id))}>
                      <X className="size-3.5" strokeWidth={1.5} /> Revoke
                    </button>
                  </span>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </Section>
  );
}

const GROUP_ROLE_HINT: Record<OrgGroupRole, string> = { admin: "manages", member: "base permissions" };

/**
 * SCIM groups linked to the org (docs/orgs.md, "Groups from an identity provider"): everyone in one
 * is a member, as long as the provider keeps them in it. Owners link and unlink, only groups they're
 * in (roll's operator: any SCIM group); a group never makes an owner. Admins see the list.
 */
function GroupLinks({ org, reloadMembers }: { org: Org; reloadMembers: () => Promise<void> }) {
  const owner = org.role == null || org.role === "owner";
  const [links, setLinks] = useState<OrgGroup[] | null>(null);
  const [groups, setGroups] = useState<Group[]>([]);
  const [group, setGroup] = useState("");
  const [role, setRole] = useState<OrgGroupRole>("member");
  const load = useCallback(async () => {
    setLinks(await orgsApi.groups(org.id).catch(() => [] as OrgGroup[]));
    if (owner) setGroups(await workspaceApi.groups().catch(() => [] as Group[]));
  }, [org.id, owner]);
  useEffect(() => {
    void load();
  }, [load]);
  const { busy, error, run } = useAction(async () => {
    await Promise.all([load(), reloadMembers()]);
  });
  // Only SCIM groups link; a person only those they're in, the operator any.
  const offered = useMemo(() => {
    const linked = new Set((links ?? []).map((l) => l.group));
    return groups.filter((g) => g.source.startsWith("scim:") && !linked.has(g.id) && (org.role == null || g.yours));
  }, [groups, links, org.role]);
  const picked = offered.some((g) => g.id === group) ? group : (offered[0]?.id ?? "");
  return (
    <Section
      id="groups"
      title="Groups from your identity provider"
      lead={`Everyone in a linked group is a member of ${org.name} while your identity provider keeps them in it. Invited members keep their own role; a group never makes an owner.`}
    >
      {owner && (
        <form
          className="flex flex-wrap items-end gap-2 rounded-xl border border-line bg-panel p-4"
          onSubmit={(e) => {
            e.preventDefault();
            if (!picked) return;
            void run("link", () => orgsApi.linkGroup(org.id, picked, role));
          }}
        >
          {offered.length === 0 ? (
            <p className="min-w-0 flex-1 text-[13px] text-muted">No group to link: groups come from your identity provider over SCIM, and you link the ones you&apos;re in.</p>
          ) : (
            <>
              <div className="min-w-0 space-y-1">
                <span className="block text-[11px] text-subtle">Group</span>
                <Select label="Group" value={picked} onChange={setGroup} options={offered.map((g) => ({ value: g.id, label: g.name, hint: `${g.members} ${g.members === 1 ? "person" : "people"}` }))} className="h-8 w-64 max-w-full" />
              </div>
              <div className="min-w-0 space-y-1">
                <span className="block text-[11px] text-subtle">Role</span>
                <Select label="Role for the group" value={role} onChange={setRole} options={ORG_GROUP_ROLES.map((r) => ({ value: r, label: r, hint: GROUP_ROLE_HINT[r] }))} className={ROLE_SELECT} />
              </div>
              <button type="submit" className={`${primary} h-8`} disabled={!picked || busy !== null}>
                <Link2 className="size-3.5" strokeWidth={1.5} /> {busy === "link" ? "Linking…" : "Link group"}
              </button>
            </>
          )}
        </form>
      )}
      <ErrorNote error={error} />
      {links === null ? (
        <Connecting shape="lines" rows={2} label="Loading groups…" />
      ) : (
        links.length > 0 && (
          <ul className="mt-3 divide-y divide-line rounded-xl border border-line bg-panel">
            {links.map((l) => (
              <li key={l.group} className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3 text-[13px]">
                <span className="min-w-0 flex-1">
                  <span title={l.name} className="block truncate font-medium">
                    {l.name}
                  </span>
                  <span className="block text-[12px] text-muted">
                    <span className="font-mono">{l.members}</span> {l.members === 1 ? "person" : "people"} · <span className="font-mono text-subtle">since {day(l.added_at)}</span>
                  </span>
                </span>
                {owner ? (
                  <Select
                    label={`${l.name}'s role`}
                    value={l.role}
                    disabled={busy !== null}
                    onChange={(r) => r !== l.role && void run(`role:${l.group}`, () => orgsApi.linkGroup(org.id, l.group, r))}
                    options={ORG_GROUP_ROLES.map((r) => ({ value: r, label: r, hint: GROUP_ROLE_HINT[r] }))}
                    className={ROLE_SELECT}
                  />
                ) : (
                  <span className="rounded-full border border-line px-2 py-0.5 text-[11.5px] text-muted">{l.role}</span>
                )}
                {owner && (
                  <button
                    type="button"
                    className={btn}
                    disabled={busy !== null}
                    onClick={async () => {
                      if (!(await confirmAction(`Unlink ${l.name} from ${org.name}? Its people who weren't invited leave the org, and their tokens confined to it stop working.`, { action: "Unlink" }))) return;
                      void run(`unlink:${l.group}`, () => orgsApi.unlinkGroup(org.id, l.group));
                    }}
                  >
                    <Unlink className="size-3.5" strokeWidth={1.5} /> Unlink
                  </button>
                )}
              </li>
            ))}
          </ul>
        )
      )}
    </Section>
  );
}

const REPO_ABOUT: Record<BaseRepoPermission, string> = {
  none: "Members see only public repositories.",
  read: "Members read and clone every repository, private ones too.",
  write: "Members also push, and open and land pull requests.",
  admin: "Members also change every repository's settings.",
};

/** What every member gets on the org's repositories and projects, before anything else. */
function BasePermissions({ org, onChanged }: { org: Org; onChanged: () => void }) {
  const [repo, setRepo] = useState<BaseRepoPermission>(org.base_repo_permission);
  const [project, setProject] = useState<BaseProjectRole>(org.base_project_role);
  const [machines, setMachines] = useState<"on" | "off">(org.member_machines === false ? "off" : "on");
  const { busy, error, run } = useAction(async () => onChanged());
  const changed = repo !== org.base_repo_permission || project !== org.base_project_role || (machines === "on") !== (org.member_machines !== false);
  return (
    <Section id="base" title="Base permissions" lead="What every member can do, read on every request: a change counts at once.">
      <div className="space-y-4 rounded-xl border border-line bg-panel p-5">
        <Field label="Repositories" hint={REPO_ABOUT[repo]}>
          <Segmented value={repo} options={BASE_REPO_PERMISSIONS.map((v) => ({ label: v, value: v }))} onChange={setRepo} />
        </Field>
        <Field label="Projects" hint={project === "none" ? "Members see only projects they're added to." : `Members are ${project === "admin" ? "an admin" : `a ${project}`} on every project.`}>
          <Segmented value={project} options={BASE_PROJECT_ROLES.map((v) => ({ label: v, value: v }))} onChange={setProject} />
        </Field>
        <Field
          label="Members' own machines"
          hint={
            machines === "on"
              ? "Members' own laptops and sandboxes can clone the org's repositories and publish to them, as far as each member reaches them."
              : `Only ${org.name}'s own machines and sandboxes work on its repositories.`
          }
        >
          <Segmented
            value={machines}
            options={[
              { label: "allowed", value: "on" },
              { label: "org's machines only", value: "off" },
            ]}
            onChange={setMachines}
          />
        </Field>
        <div className="flex justify-end">
          <button type="button" className={primary} disabled={!changed || busy !== null} onClick={() => void run("base", () => orgsApi.update(org.id, { base_repo_permission: repo, base_project_role: project, member_machines: machines === "on" }))}>
            {busy ? "Saving…" : "Save permissions"}
          </button>
        </div>
        <ErrorNote error={error} />
      </div>
    </Section>
  );
}

/** A new name: the old one keeps leading here (301 at the API, 308 for pages) until someone takes it, 90 days from now at the earliest. */
function Rename({ org }: { org: Org }) {
  const navigate = useNavigate();
  const site = useSiteHost();
  const [name, setName] = useState("");
  const status = useOwnerName(name === org.name ? "" : name);
  const { busy, error, run } = useAction(async () => {});
  return (
    <Section id="rename" title="Rename" lead={`${site}/${org.name} and its repositories' old addresses redirect to the new name. ${org.name} stays yours for 90 days; after that somebody else can take it.`}>
      {org.name_free_at !== undefined && (
        <p role="status" className="mb-3 rounded-xl border border-line bg-panel px-4 py-3 text-[13px] leading-relaxed text-muted">
          <span className="text-fg">
            {org.name} comes free on {new Date(org.name_free_at).toLocaleDateString("en-GB", { day: "numeric", month: "long" })}.
          </span>{" "}
          Nothing is in the organisation. A repository with code, an app or a database in it, or a plan, keeps the name.
        </p>
      )}
      <form
        className="flex flex-wrap items-start gap-2 rounded-xl border border-line bg-panel p-4"
        onSubmit={(e) => {
          e.preventDefault();
          if (status.state !== "available") return;
          void run("rename", async () => {
            const o = await orgsApi.update(org.id, { name });
            await loadOrgs();
            navigate({ href: `/${o.name}?tab=settings` });
          });
        }}
      >
        <div className="min-w-0 flex-1">
          <input aria-label="New name" className={`${input} h-8 w-full font-mono`} value={name} placeholder={org.name} onChange={(e) => setName(e.target.value.toLowerCase())} spellCheck={false} autoComplete="off" />
          <div className="mt-1">
            {status.domain ? <NameProof key={name} name={name} domain={status.domain} onProved={status.again} /> : <NameHint status={status} available={`${site}/${name} is free`} />}
          </div>
        </div>
        <button type="submit" className={`${btn} h-8`} disabled={status.state !== "available" || busy !== null}>
          {busy ? "Renaming…" : "Rename"}
        </button>
      </form>
      <ErrorNote error={error} />
    </Section>
  );
}

/** Deleting the org: only once it holds nothing, and only with its name typed. */
function DeleteOrg({ org }: { org: Org }) {
  const navigate = useNavigate();
  const [typed, setTyped] = useState("");
  const { busy, error, run } = useAction(async () => {});
  return (
    <Section id="danger" title="Delete" lead="Only an empty organisation can go: move or delete its repositories and projects first. Its members and invites go with it. Its name stays yours for 90 days; after that somebody else can take it.">
      <form
        className="flex flex-wrap items-end gap-2 rounded-xl border border-danger/30 bg-panel p-4"
        onSubmit={(e) => {
          e.preventDefault();
          if (typed !== org.name) return;
          void run("delete", async () => {
            await orgsApi.remove(org.id);
            await loadOrgs();
            navigate({ href: appHref() });
          });
        }}
      >
        <Field label={`Type ${org.name} to confirm`}>
          <input aria-label="Confirm the name" className={`${input} h-8 w-64 max-w-full font-mono`} value={typed} onChange={(e) => setTyped(e.target.value)} spellCheck={false} autoComplete="off" />
        </Field>
        <button type="submit" className={`${danger} h-8`} disabled={typed !== org.name || busy !== null}>
          <Trash2 className="size-3.5" strokeWidth={1.5} /> {busy ? "Deleting…" : "Delete organisation"}
        </button>
      </form>
      <ErrorNote error={error} />
    </Section>
  );
}
