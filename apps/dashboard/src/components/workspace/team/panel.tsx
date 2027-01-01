import { useEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { Check, ChevronDown, ChevronRight, Copy, UserPlus, Users } from "lucide-react";
import { Portrait } from "@/components/repo/avatar";
import { useSession } from "@/lib/accounts-session";
import { copyPlain } from "@/lib/clipboard";
import { useKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { useShownOnce } from "../../resource/here";
import { secretsApi } from "@/lib/secrets-api";
import { workspaceApi, type Group, type GroupRole, type GroupRoleName, type Invite, type InvitedRepo, type Role, type RoleRules, type WorkspaceProject } from "@/lib/workspace-api";
import { controlsFor, developerReach, grantable, groupControlsFor, groupGrantable, manages, type ReachedEnvironment } from "@/lib/workspace-members";
import { resourceKey } from "@/lib/resource-key";
import { missing } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { managesOrg, orgsApi, type Org } from "@/lib/orgs-api";
import { useOrgs } from "@/lib/org-scope";
import { goesWith, groupCalled, invitesPath, orgOf, useProjectPeople, type Person } from "./people";
import { Asks } from "./asks";
import { openTeam } from "./open";
import { endKeys, type MadeKey } from "./keys";
import { AwayFor } from "./made-keys";
import { lent, lentSaid, useAsks, usePolicy, yesesOf, type SaidYes } from "./role";
import { OpenToThem, useProtect, type Protect } from "./protect";
import { some, StillKnows, wentOut, type Left } from "./to-change";
import { CodeTicks, useCodeTicks, type Code } from "./code-ticks";
import type { Draft } from "./open";
import { useOn, useRuns } from "./runs";
import { exceptions, inShort, list, repoName, roleName, saysOf, staysIn, through, type Usual } from "./words";
import { envName } from "../../resource/service/words";
import { FIND_FROM, found } from "@/lib/find";

/** Answers whether it took it. */
type Named = ReachedEnvironment & { name: string };
export type First = (by: "escape" | "outside") => boolean;

type Rights = { role: Role; environments: string[] | null };
const same = (a: Rights, b: Rights) => a.role === b.role && JSON.stringify(a.environments) === JSON.stringify(b.environments);
const onDay = (at: number) => new Date(at).toLocaleDateString(undefined, { month: "short", day: "numeric" });
const days = (until: number) => {
  const n = Math.max(0, Math.ceil((until - Date.now()) / 86_400_000));
  return n === 1 ? "1 day left" : `${n} days left`;
};
const said = (e: unknown) => {
  const s = e instanceof Error ? e.message : String(e);
  // A code alone tells nobody anything.
  if (/^[a-z]+(_[a-z]+)*$/.test(s)) return "";
  // An address stays as it's written.
  return /^\S*@/.test(s) ? s : s.charAt(0).toUpperCase() + s.slice(1);
};

/** The code an invite opens, to whoever may know which. */
const pushes = (repos: readonly InvitedRepo[] | undefined) => {
  const known = (repos ?? []).filter((r) => r.permission === "write").map((r) => r.name && repoName(r.name));
  const names = known.filter((n) => !!n) as string[];
  const hidden = known.length - names.length;
  return known.length ? `Can push to ${list([...names, ...(hidden ? [hidden === 1 ? "a repository you can't see" : `${hidden} repositories you can't see`] : [])])}` : "";
};

/** Role and, for a developer, where: the same choice for an invite, a member and a group. */
function RightsOf({ of, roles, envs, usual: def, project, people, asks, protect, called, code, change: to }: { usual: Usual; /** What an invite opens besides. */ code?: Code; of: Rights; roles: readonly Role[]; envs?: Named[]; project: WorkspaceProject; people: readonly Person[]; asks: boolean; protect: Protect; called: (slug: string) => string; change: (to: Rights) => void }) {
  const { inventory, refused, unread, off } = useWorkspace();
  const apps = useRuns();
  const cards = useOn(project).filter((r) => r.kind !== "ci").map((r) => ({ ...r, key: resourceKey(r), name: (inventory.get(resourceKey(r)) ?? missing(r, { refused, unread, off })).name, members: protect.members(resourceKey(r)) }));
  const ticks = of.role !== "viewer" && code?.repos.length ? code : undefined;
  // What its tick says isn't said again.
  const { says, marked } = exceptions(of, ticks ? cards.filter((c) => c.kind !== "repo" || !ticks.repos.some((r) => r.ref === c.ref)) : cards, def);
  /** What was asked about a card was about the rights before. */
  const change = (rights: Rights) => (protect.asking && protect.ask(), to(rights));
  const standard = (envs ?? []).filter((e) => e.kind === "standard");
  const usual = developerReach(standard, null, def);
  const on = developerReach(standard, of.environments, def);
  const flip = (slug: string) => {
    const next = on.includes(slug) ? on.filter((s) => s !== slug) : [...on, slug];
    // A pattern somebody typed (`pv-*`) stays: it isn't one of these.
    const typed = (of.environments ?? []).filter((e) => !standard.some((s) => s.slug === e));
    const plain = !typed.length && next.length === usual.length && usual.every((s) => next.includes(s));
    change({ role: "developer", environments: plain ? null : [...next, ...typed] });
  };
  return (
    <>
      <div role="group" aria-label="Role" className="tw-roles">
        {roles.map((r) => (
          <button key={r} type="button" aria-pressed={r === of.role} onClick={() => r !== of.role && change({ role: r, environments: null })}>
            <i />
            <strong>{roleName(r)}</strong>
            <small>{saysOf(r, def)}</small>
          </button>
        ))}
      </div>
      {of.role === "developer" && standard.length > 0 && (
        <div role="group" aria-label="Sees and changes values in" className="tw-envs">
          <span>Values and settings in</span>
          <span>
            {standard.map((e) => (
              <button key={e.slug} type="button" aria-pressed={on.includes(e.slug)} disabled={on.length === 1 && on[0] === e.slug} onClick={() => flip(e.slug)}>
                {on.includes(e.slug) && <Check size={14} strokeWidth={1.75} />}
                {e.name}
              </button>
            ))}
          </span>
          {on.includes("production") && <p>They read and change Production&apos;s values.{apps && " Deploying there stays with admins."}</p>}
        </div>
      )}
      {ticks && <CodeTicks of={ticks} />}
      <OpenToThem cards={marked} project={project} people={people} asks={asks} of={protect} called={called} />
      {says.map((line) => (
        <p key={line} className="tw-fine">
          {line}
        </p>
      ))}
    </>
  );
}

function Row({ face, name, lines, role, open, onOpen, children }: { face: ReactNode; name: ReactNode; lines: ReactNode[]; role: string; open?: boolean; /** Left out where it's not theirs to change. */ onOpen?: () => void; children?: ReactNode }) {
  return (
    <li data-open={open || undefined}>
      <div className="tw-row">
        {face}
        <span>
          <strong>{name}</strong>
          {lines.filter(Boolean).map((l, i) => (
            <small key={i}>{l}</small>
          ))}
        </span>
        {onOpen ? (
          <button type="button" className="tw-role" aria-expanded={!!open} onClick={onOpen}>
            {role} <ChevronDown size={14} strokeWidth={1.5} />
          </button>
        ) : (
          <em>{role}</em>
        )}
      </div>
      {open && <div className="tw-edit">{children}</div>}
    </li>
  );
}

/** Somebody about to be taken out: what goes with it is said before it's pressed for good, and nothing else stands there meanwhile. */
type Leaving = { /** Whose row it was asked in. */ at: string; face: ReactNode; name: ReactNode; says: string; sure: string; run: (end: MadeKey[], left: Left | undefined, over: SaidYes[]) => void; /** Whose keys are named, where they go for good. */ made?: Pick<Parameters<typeof AwayFor>[0], "project" | "whose" | "who" | "named" | "iGo" | "yeses" | "mayEnd"> };
function Sure({ of: { face, name, says, sure, run, made }, busy, cancel, wrong }: { of: Leaving; busy: boolean; cancel: () => void; wrong: ReactNode }) {
  return (
    <section className="tw-invite tw-leaving">
      <h2>
        {face} <span>{name}</span>
      </h2>
      {made ? (
        <AwayFor {...made} says={says} sure={sure} busy={busy} cancel={cancel} run={run} />
      ) : (
        <div className="tw-sure" role="group" aria-label={sure}>
          <p>{says}</p>
          <button type="button" className="tw-small" onClick={cancel} autoFocus>
            Cancel
          </button>
          <button type="button" className="tw-small tw-red" disabled={busy} onClick={() => run([], undefined, [])}>
            {sure}
          </button>
        </div>
      )}
      {wrong}
    </section>
  );
}

const Away = ({ word, press, focus }: { word: string; press: () => void; focus?: boolean }) => (
  <button type="button" className="tw-away" autoFocus={focus} onClick={press}>
    {word}
  </button>
);

/** A group's face, or the picture of the organisation it's shared with. */
const GroupFace = ({ org }: { org?: string }) =>
  org ? (
    <Portrait name={org} size={28} org />
  ) : (
    <i className="tw-letter">
      <Users size={14} strokeWidth={1.5} />
    </i>
  );
const calledOrg = (o: Pick<Org, "name" | "display_name">) => o.display_name || o.name;
/** As many organisations are offered before anything is typed. */
const OFFERED = 3;

const Letter = ({ of }: { of: string }) => <i className="tw-letter">{(of[0] ?? "?").toUpperCase()}</i>;

/** Who's in the project, what each may do, and letting one more in. */
export default function PeoplePanel({ project, first, invite: typed, draft: wished, at, close, onLeft, history, deploys }: { project: WorkspaceProject; first: RefObject<First | null>; invite?: string; /** What a link fills the invite in with. */ draft?: Draft; /** Whose role to change. */ at?: string; close: () => void; /** After somebody left the project themselves. */ onLeft: () => void; /** Shows who did what. */ history?: () => void; /** Shows who can put something live. */ deploys?: () => void }) {
  const session = useSession();
  const user = session.status === "signed_in" ? session.user : undefined;
  // roll's admins act as its operator, also where they're a member.
  const self = user && !user.admin ? user.id : undefined;
  const me = project.role;
  const { people, groups, unseen, error, again } = useProjectPeople(project);
  const invites = useKnown<Invite[]>(manages(me) ? invitesPath(project.id) : null);
  const mine = useKnown<Group[]>(manages(me) ? "/v1/workspace/groups" : null);
  const { orgs } = useOrgs();
  const while_ = usePolicy(project.id).value;
  // Whoever may ask for a role goes there from here, and is asked where at once.
  const envs = useKnown<Named[]>(manages(me) || while_?.enabled ? `/v1/secrets/projects/${encodeURIComponent(project.id)}/environments` : null, { read: () => secretsApi(project.id).environments() });

  const rules = useKnown<RoleRules>("/v1/workspace/roles").value;
  const usual = rules?.developer_default ?? "unprotected";
  const protect = useProtect(project);
  const code = useCodeTicks(project.id, !!self && manages(me) && !!rules?.invite_repos, wished?.push);
  const [find, setFind] = useState("");
  const asks = useAsks(project.id);
  const waiting = asks.now.filter((a) => !lent(a));
  const called = (slug: string) => envs.value?.find((e) => e.slug === slug)?.name ?? envName(slug);

  const [mail, setMail] = useState(typed ?? "");
  const [draft, setDraft] = useState<(Rights & { group?: Group; org?: Org }) | undefined>(typed && wished && grantable(me).includes(wished.role) ? { role: wished.role, environments: wished.environments } : undefined);
  const [link, setLink] = useShownOnce<{ email: string; url: string; mailed?: boolean; replaced_repos?: InvitedRepo[] }>("the link");
  const [copied, setCopied] = useState(false);
  const [opened, setOpened] = useState(at ?? "");
  const [wrong, setWrong] = useState<{ at: string; says: string }>();
  const [busy, setBusy] = useState(false);
  const [leaving, setLeaving] = useState<Leaving>();
  /** Whose question was put away: the button that asked it has the focus again. */
  const [stays, setStays] = useState("");
  const latest = useRef(again);
  latest.current = again;
  // Opened to invite somebody: the address is the next thing they type.
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (typed === undefined) return;
    if (typed) setMail(typed);
    field.current?.focus();
  }, [typed]);

  /** Puts the question away, and everything it stood in front of is back. */
  const put = () => (setStays(leaving!.at), setLeaving(undefined), setWrong(undefined));
  useEffect(() => {
    first.current = (by) => {
      // A link that's gone from here is gone: a press beside it only goes back to the list.
      if (link) setLink(undefined);
      else if (leaving && by === "escape") put();
      else if (protect.asking && by === "escape") protect.ask();
      else if (draft && by === "escape") setDraft(undefined);
      else return false;
      setCopied(false);
      setWrong(undefined);
      return true;
    };
    return () => void (first.current = null);
  }, [first, link, draft, leaving, protect]);
  /** Somebody whose role changes stays where they are until this is opened again. */
  const order = useRef<string[]>([]);
  if (people) order.current.push(...people.map((p) => p.user).filter((u) => !order.current.includes(u)));
  const rows = people && [...people].sort((a, b) => order.current.indexOf(a.user) - order.current.indexOf(b.user));

  /** What every choice of a role here is drawn with. */
  const shown = { usual, envs: envs.value, project, people: people ?? [], asks: !!while_?.enabled, protect, called };
  const act = async (at: string, run: () => Promise<unknown>) => {
    setWrong(undefined);
    setBusy(true);
    try {
      await run();
      await Promise.all([latest.current(), invites.again()]);
      return true;
    } catch (e) {
      setWrong({ at, says: said(e) || "That didn't work. Try again." });
      return false;
    } finally {
      setBusy(false);
    }
  };
  /** Ends what somebody left behind: keys, and roles they said yes to. They're out already, so what didn't end is said where it stays. */
  const ended = async (keys: MadeKey[], roles: SaidYes[]) => {
    if (!keys.length && !roles.length) return;
    const [left, on] = await Promise.all([endKeys(keys), endKeys(roles)]);
    if (roles.length) void asks.again();
    const role = (of: SaidYes[]) => `role${of.length === 1 ? "" : "s"} of ${list(of.map((r) => r.name))}`;
    if (!left.length && !on.length)
      return showNotice({ text: !keys.length ? `The ${role(roles)} ended` : `${keys.length === 1 ? `${keys[0].name} doesn't` : `${keys.length} keys don't`} work any more${roles.length ? `, and the ${role(roles)} ended` : ""}` });
    const what = [...left.map((k) => k.name), ...(on.length ? [`the ${role(on)}`] : [])];
    showNotice({ text: `Couldn't end ${list(what)}, so ${what.length === 1 && on.length < 2 ? "it goes" : "they go"} on.`, error: true, action: { label: "Try again", run: () => void ended(left, on) } });
  };
  /** Theirs to end only while they're in, so that comes before they go. */
  const leaveAfter = async (keys: MadeKey[], leave = () => workspaceApi.leave(project.id)) => {
    const left = await endKeys(keys);
    if (left.length) throw new Error(`You're still in: ${left.map((k) => k.name).join(", ")} couldn't be ended. Try again, or untick ${left.length === 1 ? "it" : "them"}.`);
    return leave();
  };
  /** Said where nothing else says it: no list of what to change, and nothing that ended with them. */
  const quietly = (who: string, one: boolean, left: Left | undefined, also: number) => !some(left) && !also && showNotice({ text: `${who} ${one ? "is" : "are"} out of ${project.name}` });
  const iLeft = () => (close(), onLeft(), showNotice({ text: `You're out of ${project.name}` }));
  const nameOf = (user: string) => people?.find((x) => x.user === user)?.handle ?? "somebody else";
  /** Who goes, with every role they have here, one for a while too. */
  const whoseOf = (p: Person) => ({ user: p.user, ways: [...p.ways, ...asks.now.filter((a) => a.user === p.user && lent(a) && !a.thing).map((a) => ({ role: a.role, environments: a.environment ? [a.environment] : null }))] });
  /** A whole group goes: who is out with it, and what they leave behind. */
  const leavingGroup = (g: GroupRole): Omit<Leaving, "face"> => {
    const { out: goers, stay } = goesWith(g.group, people ?? []);
    const others = unseen.filter((u) => u !== groupCalled(g));
    const org = orgs.find((o) => o.id === orgOf(g));
    const all = goers.map((p) => p.handle);
    const iGo = goers.some((p) => p.user === self);
    const onlyMe = iGo && all.length === 1;
    const who = onlyMe ? "You" : list(all);
    // Whoever runs the organisation takes it out from there, whatever they may do here.
    const remove = () => (org && !groupGrantable(me).includes(g.role) ? orgsApi.endShare(org.id, project.id) : workspaceApi.removeGroupRole(project.id, g.group));
    const says = unseen.includes(groupCalled(g))
      ? `Whoever is only in through ${g.name} will be out at once. You can't see who that is, so the keys they made can't be named here. They go on working.`
      : g.members === 0
        ? `Nobody is in ${g.name}, so nobody will be out.`
        : [
            all.length ? `${who} ${all.length === 1 && !onlyMe ? "is" : "are"} in only through ${g.name}${others.length ? ", as far as you can see," : ""} and will be out at once. ${onlyMe ? "Your" : "Their"} tokens for ${project.name} will stop working.${iGo && !onlyMe ? " That includes you." : ""}` : "Nobody will be out.",
            stay.length > 0 && `${list(stay.map((p) => p.handle))} ${stay.length === 1 ? "stays" : "stay"} in another way.`,
          ]
            .filter(Boolean)
            .join(" ");
    const goes = new Set(goers.map((p) => p.user));
    const yeses = goers.flatMap((p) => yesesOf(asks.now.filter((a) => !goes.has(a.user)), p.user, nameOf, called));
    return {
      at: g.group,
      name: g.name,
      sure: orgOf(g) ? "Stop sharing" : "Remove",
      says,
      made: goers.length ? { project, whose: goers.map(whoseOf), who, named: all.length === 1 ? undefined : nameOf, iGo, yeses: iGo ? [] : yeses.filter((y, i) => yeses.findIndex((x) => x.id === y.id) === i), mayEnd: manages(me) } : undefined,
      run: (end, left, over) =>
        void act(g.group, () => (iGo ? leaveAfter(end, remove) : remove())).then((went) => {
          if (!went) return;
          setLeaving(undefined);
          if (iGo) return iLeft();
          if (left) wentOut(project.id, who, left);
          if (all.length) quietly(who, all.length === 1, left, end.length + over.length);
          void ended(end, over);
        }),
    };
  };
  const Wrong = ({ at }: { at: string }) => (wrong?.at === at ? <p role="alert" className="tw-wrong">{wrong.says}</p> : null);

  const inGroups = me === undefined ? undefined : new Set([...(mine.value ?? []).filter((g) => g.yours).map((g) => g.id), ...(groups ?? []).filter((g) => orgs.some((o) => o.id === orgOf(g))).map((g) => g.group)]);
  const owners = (people ?? []).filter((p) => p.direct?.role === "owner" && !p.inactive).length;
  const wanted = mail.trim();
  const offered = wanted.length > 0 && !wanted.includes("@") ? (mine.value ?? []).filter((g) => !groups?.some((h) => h.group === g.id) && (!inGroups || inGroups.has(g.id)) && g.name.toLowerCase().includes(wanted.toLowerCase())).slice(0, 4) : [];

  /** Organisations it can be shared with: those they're in that aren't in on it yet. Read once it's known which are. */
  const shareable = manages(me) && groups ? orgs.filter((o) => o.id !== project.owner && !groups.some((g) => orgOf(g) === o.id)) : [];
  const named = (o: Org) => [o.name, o.display_name].some((n) => n.toLowerCase().includes(wanted.toLowerCase()));
  const offeredOrgs = wanted.includes("@") ? [] : wanted ? shareable.filter(named).slice(0, 4) : shareable.slice(0, OFFERED);

  const change = async (p: Person, to: Rights) => {
    const was: Rights = { role: p.direct!.role, environments: p.direct!.environments };
    if (same(was, to)) return;
    if (!(await act(p.user, () => workspaceApi.setRole(project.id, p.user, to.role, to.environments)))) return;
    showNotice({
      text: was.role === to.role ? `${p.handle} builds in ${to.environments?.map(called).join(", ") || "what isn't Production"} now` : `${p.handle} is ${/^[ao]/.test(to.role) ? "an" : "a"} ${to.role} now`,
      action: { label: "Undo", run: () => void workspaceApi.setRole(project.id, p.user, was.role, was.environments).then(() => latest.current(), (e) => showNotice({ text: `${p.handle} is still ${to.role}: ${said(e)}`, error: true })) },
    });
  };

  const next = (e: React.FormEvent) => {
    e.preventDefault();
    protect.fresh();
    code.fresh();
    if (offeredOrgs.length) return setDraft({ role: "developer", environments: null, org: offeredOrgs[0] });
    if (offered.length) return setDraft({ role: "developer", environments: null, group: offered[0] });
    const says = !/^\S+@\S+\.\S+$/.test(wanted) ? "Not a whole e-mail address" : people?.some((p) => p.email?.toLowerCase() === wanted.toLowerCase()) ? `${wanted} is in already` : "";
    if (says) return setWrong({ at: "mail", says });
    setWrong(undefined);
    setDraft({ role: "developer", environments: null });
  };

  if (link)
    return (
      <section className="tw-invite">
        <h2>
          <Letter of={link.email} /> {link.email}
        </h2>
        <p>
          {link.mailed === undefined ? "Send them this link." : link.mailed ? `We've sent it to ${link.email}. You can also send the link yourself.` : "Send this link yourself."} It works once, for 7 days, and only for that address.
          {link.mailed === undefined && " If they have a roll account, it's in their mail too."}
        </p>
        {!!link.replaced_repos?.length && <p>{pushes(link.replaced_repos).replace("Can push", "The invite they had also let them push") || "The invite they had also let them read code"}. This one doesn&apos;t.</p>}
        <button
          type="button"
          className="tw-copy"
          autoFocus
          onClick={() =>
            void copyPlain(link.url).then(
              () => setCopied(true),
              () => setWrong({ at: "link", says: "Couldn't copy it. Select the link and copy it yourself." }),
            )
          }
        >
          <code title={link.url}>{link.url}</code>
          {copied ? <Check size={15} strokeWidth={1.5} className="tw-good" /> : <Copy size={15} strokeWidth={1.5} />}
        </button>
        <Wrong at="link" />
        <footer>
          <span role="status">{copied ? "Copied" : ""}</span>
          <button type="button" className="tw-main tw-second" onClick={() => (setLink(undefined), setCopied(false))}>
            Done
          </button>
        </footer>
      </section>
    );

  if (leaving) return <Sure of={leaving} busy={busy} cancel={put} wrong={<Wrong at={leaving.at} />} />;

  if (draft) {
    const { group, org } = draft;
    const filled = !group && !org && !!wished && wanted === typed;
    return (
      <form
        className="tw-invite"
        onSubmit={async (e) => {
          e.preventDefault();
          const ok = await act("draft", async () => {
            if (org) await workspaceApi.shareWithOrg(project.id, org.id, draft.role as GroupRoleName, draft.environments);
            else if (group) await workspaceApi.setGroupRole(project.id, group.id, draft.role as GroupRoleName, draft.environments);
            else {
              const made = await workspaceApi.invite(project.id, wanted, draft.role, draft.environments, draft.role === "viewer" ? [] : code.chosen());
              setLink(made, { name: `The invite for ${made.email}`, unseen: "its link", end: () => workspaceApi.revokeInvite(project.id, made.id).then(invites.again) });
            }
          });
          if (!ok) return;
          if (org) showNotice({ text: `${project.name} is shared with ${calledOrg(org)}` });
          setMail("");
          setDraft(undefined);
        }}
      >
        <h2>
          {org || group ? <GroupFace org={org?.name} /> : <Letter of={wanted} />}
          {org ? calledOrg(org) : group ? group.name : wanted}
          {(org || group) && <small>{(org ?? group)!.members === 1 ? "1 person" : `${(org ?? group)!.members} people`}</small>}
        </h2>
        {org && <p className="tw-fine">Everybody in {calledOrg(org)} gets in, whoever joins later too. {project.owner === user?.id ? "It stays yours, and on your bill." : "Who owns it and pays for it doesn't change."}</p>}
        {filled && <p className="tw-fine">A link filled this in. Check it before you send it.</p>}
        <RightsOf {...shown} of={draft} code={group || org ? undefined : code} roles={group || org ? groupGrantable(me) : grantable(me)} change={(to) => setDraft({ ...to, group, org })} />
        <Wrong at="draft" />
        {!protect.asking && (
          <footer>
            {/* It's mailed at once, so the Enter after the address isn't one away from sending it. */}
            <button type="button" className="tw-main tw-second" autoFocus={!protect.last} onClick={() => (setDraft(undefined), setWrong(undefined))}>
              Back
            </button>
            <button className="tw-main" disabled={busy || protect.busy}>
              {busy ? (org ? "Sharing…" : "Sending…") : org ? "Share" : group ? "Add group" : "Send invite"}
            </button>
          </footer>
        )}
      </form>
    );
  }

  return (
    <>
      {error ? (
        <div className="tw-say">
          <p>Couldn&apos;t read who&apos;s in {project.name}. {said(error)}</p>
          <button type="button" className="tw-small" onClick={() => void again()}>
            Try again
          </button>
        </div>
      ) : !people ? (
        <div className="tw-wait" aria-busy="true" aria-label="Loading">
          <i />
          <i />
          <i />
        </div>
      ) : (
        <>
        <StillKnows project={project} />
        {waiting.length > 0 && (
          <div className="tw-waiting">
            <Asks asks={waiting} called={called} />
          </div>
        )}
        <ul className="tw-people">
          {people.length > FIND_FROM && (
            <li className="tw-find">
              <input value={find} onChange={(e) => setFind(e.target.value)} placeholder={`Find one of ${people.length}`} aria-label="Find somebody" autoComplete="off" spellCheck={false} />
            </li>
          )}
          {people.length === 0 && <li className="tw-say">Nobody is in {project.name} yet.</li>}
          {rows!.filter((p) => found(find, p.handle, p.email, p.ways[0].role)).map((p) => {
            const [top, ...others] = p.ways;
            // Who owns it may do everything already: what else lets them in adds nothing.
            const more = top.from === "direct" && top.role === "owner" ? [] : others;
            /** What they keep when their own role goes. */
            const still = p.ways.find((w) => w.from !== "direct");
            const may = p.direct && controlsFor(me, self, p.direct, owners);
            const key = p.user;
            const you = p.user === user?.id;
            const stuck = you && !may?.leave && !may?.remove;
            const can = stuck || (may && (may.changeRole || may.remove || may.leave));
            const face = <Portrait name={p.handle} size={28} />;
            const yeses = manages(me) ? yesesOf(asks.now, p.user, nameOf, called) : [];
            const theirs = still ? undefined : { project, whose: [whoseOf(p)], yeses, mayEnd: manages(me) };
            return (
              <Row
                key={key}
                face={face}
                name={
                  <>
                    {p.handle}
                    {you && " (you)"} {p.email && <small title={p.email}>{p.email}</small>}
                  </>
                }
                lines={[top.role === "developer" && inShort(top, usual, called), through(top), ...more.map((w) => (w.from === "direct" ? `${roleName(w.role)} of their own` : w.role === top.role ? through(w).replace("Through", "Also through") : `${roleName(w.role)} ${through(w).replace("Through", "through")}`)), ...asks.now.filter((a) => a.user === p.user && lent(a)).map((a) => (
                    <button key={a.id} type="button" className="tw-link" onClick={() => openTeam({ what: "ask", id: a.id })}>
                      {lentSaid(a, called)}
                    </button>
                  )), p.inactive && "Account turned off"]}
                role={roleName(top.role)}
                open={opened === key}
                onOpen={can ? () => (setOpened(opened === key ? "" : key), setWrong(undefined), protect.ask()) : undefined}
              >
                {may?.changeRole && <RightsOf {...shown} of={p.direct!} roles={grantable(me)} change={(to) => void change(p, to)} />}
                {p.inactive && <p className="tw-fine">They can&apos;t sign in until their account is turned on again. Your identity provider does that, or whoever runs roll for you.</p>}
                {stuck && <p className="tw-fine">{staysIn(p, project.name)}</p>}
                {/* Whoever runs this roll is offered it for themselves too, and sees the project either way. */}
                {may?.remove && (
                  <Away
                    word={you ? `Leave ${project.name}` : `Remove from ${project.name}`}
                    focus={stays === key}
                    press={() =>
                      setLeaving({
                        at: key,
                        face,
                        name: you ? `${p.handle} (you)` : p.handle,
                        sure: you ? "Leave" : "Remove",
                        says: you ? `You'll lose your own role. You run this roll, so you still see ${project.name}.` : still ? `${p.handle} will lose their own role, and stay in as ${still.role} ${through(still).replace("Through", "through")}.` : `${p.handle} will be out at once, and their tokens for ${project.name} will stop working.`,
                        made: theirs && { ...theirs, who: you ? "You" : p.handle, iGo: false },
                        run: (end, left, over) =>
                          void act(key, () => workspaceApi.removeMember(project.id, p.user)).then((gone) => {
                            if (!gone) return;
                            setLeaving(undefined);
                            if (left && !you) wentOut(project.id, p.handle, left);
                            if (!still) quietly(you ? "You" : p.handle, !you, left, end.length + over.length);
                            void ended(end, over);
                          }),
                      })
                    }
                  />
                )}
                {may?.leave && (
                  <Away
                    word={`Leave ${project.name}`}
                    focus={stays === key}
                    press={() =>
                      setLeaving({
                        at: key,
                        face,
                        name: `${p.handle} (you)`,
                        sure: "Leave",
                        says: still ? `You'll lose your own role, and stay in as ${still.role} ${through(still).replace("Through", "through")}.` : `You'll be out at once, and your tokens for ${project.name} will stop working. To come back, somebody has to invite you.`,
                        made: theirs && { ...theirs, who: "You", yeses: [] },
                        run: (end) => {
                          setWrong(undefined);
                          setBusy(true);
                          void leaveAfter(end)
                            .then(
                              () => (still ? (setLeaving(undefined), void again()) : iLeft()),
                              (e) => setWrong({ at: key, says: said(e) || "That didn't work. Try again." }),
                            )
                            .finally(() => setBusy(false));
                        },
                      })
                    }
                  />
                )}
                <Wrong at={key} />
              </Row>
            );
          })}
          {groups?.map((g) => {
            const may = groupControlsFor(me, g, inGroups);
            const org = orgOf(g);
            const its = orgs.find((o) => o.id === org);
            /** The organisation's owners and admins may end it from their side. */
            const ends = may.remove || (!!its && managesOrg(its.role));
            const face = <GroupFace org={org && (its?.name ?? g.name)} />;
            return (
              <Row
                key={g.group}
                face={face}
                name={g.name}
                lines={[`${org ? "Everybody in it" : "Group"}, ${g.members === 1 ? "1 person" : `${g.members} people`}`]}
                role={roleName(g.role)}
                open={opened === g.group}
                onOpen={may.change || ends ? () => (setOpened(opened === g.group ? "" : g.group), protect.ask()) : undefined}
              >
                {may.change && <RightsOf {...shown} of={g} roles={groupGrantable(me)} change={(to) => void act(g.group, () => workspaceApi.setGroupRole(project.id, g.group, to.role as GroupRoleName, to.environments))} />}
                {ends && <Away word={org ? `Stop sharing with ${g.name}` : `Remove from ${project.name}`} focus={stays === g.group} press={() => setLeaving({ ...leavingGroup(g), face })} />}
                <Wrong at={g.group} />
              </Row>
            );
          })}
          {invites.value?.map((i) => (
            <Row
              key={i.id}
              face={<Letter of={i.email} />}
              name={i.email}
              lines={[i.state === "waiting_admin" ? `Waiting to be let into roll${i.waiting_since ? ` since ${onDay(i.waiting_since)}` : ""}` : `Invited, ${days(i.expires_at)}`, pushes(i.repos)]}
              role={roleName(i.role)}
              open={opened === i.id}
              onOpen={grantable(me).includes(i.role) ? () => setOpened(opened === i.id ? "" : i.id) : undefined}
            >
              {i.state === "waiting_admin" && <p className="tw-fine">roll is in beta and lets people in a few at a time. They get a mail when it&apos;s their turn. This invite has {days(i.expires_at)}.</p>}
              <p className="tw-fine">{inShort(i, usual, called)}. For another role, invite them again. The link they have stops working then.</p>
              <Away
                word="Take back the invite"
                press={() =>
                  void act(i.id, () => workspaceApi.revokeInvite(project.id, i.id)).then((ok) => ok && showNotice({ text: `The invite to ${i.email} doesn't work any more` }))
                }
              />
              <Wrong at={i.id} />
            </Row>
          ))}
        </ul>
        </>
      )}
      {unseen.length > 0 && people && <p className="tw-unseen">Somebody may be missing here. You can&apos;t see who is in {unseen.join(" or ")}.</p>}
      {manages(me) && (
        <form className="tw-add" noValidate onSubmit={next}>
          <UserPlus size={15} strokeWidth={1.5} />
          <input ref={field} value={mail} onChange={(e) => (setMail(e.target.value), setWrong(undefined))} placeholder={mine.value?.length ? "Email or group" : shareable.length > OFFERED ? "Email or organisation" : "Invite by email"} aria-label="Invite by email" inputMode="email" autoComplete="off" autoCapitalize="none" spellCheck={false} aria-invalid={wrong?.at === "mail" || undefined} aria-describedby={wrong?.at === "mail" ? "tw-mail" : undefined} />
          <button className="tw-small tw-solid" disabled={!wanted}>
            Next
          </button>
          {wrong?.at === "mail" && (
            <small id="tw-mail" role="alert">
              {wrong.says}
            </small>
          )}
          {offeredOrgs.length + offered.length > 0 && (
            <div className="tw-offer">
              {offeredOrgs.map((o) => (
                <button type="button" key={o.id} onClick={() => (protect.fresh(), setWrong(undefined), setDraft({ role: "developer", environments: null, org: o }))}>
                  <Portrait name={o.name} size={18} org /> Everybody in {calledOrg(o)}
                </button>
              ))}
              {offered.map((g) => (
                <button type="button" key={g.id} onClick={() => setDraft({ role: "developer", environments: null, group: g })}>
                  <Users size={14} strokeWidth={1.5} /> {g.name}
                </button>
              ))}
            </div>
          )}
        </form>
      )}
      {(while_?.enabled || (while_ && manages(me))) && (
        <button type="button" className="tw-foot" onClick={() => openTeam({ what: "role" })}>
          A role for a while <ChevronRight size={14} strokeWidth={1.5} />
        </button>
      )}
      {deploys && (
        <button type="button" className="tw-foot" onClick={deploys}>
          Deploys to Production <ChevronRight size={14} strokeWidth={1.5} />
        </button>
      )}
      {history && (
        <button type="button" className="tw-foot" onClick={history}>
          Who did what <ChevronRight size={14} strokeWidth={1.5} />
        </button>
      )}
    </>
  );
}
