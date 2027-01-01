import { ArrowUpRight, Plus } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { Link } from "@/components/link";
import { goDesk } from "@/lib/desk-switch";
import { useOrgs } from "@/lib/org-scope";
import { managesOrg, orgsApi, type Affiliated, type Org, type OrgInvite, type OrgMember } from "@/lib/orgs-api";
import { Dialog } from "../agents/ui/dialog";
import { useKept } from "../agents/ui/kept";
import { LoadFailed } from "../loading";
import { Invitations, Members } from "../owner/org-settings";
import { Portrait } from "../repo/avatar";
import { NewOrg } from "./new-org";
import { openNewAffiliated, openOrg, setOrgSheet, useOrgSheet } from "./org-sheet-open";

const close = () => setOrgSheet(null);
const go = "inline-flex h-8 items-center gap-1 rounded-lg px-2.5 text-[12.5px] text-muted transition-colors hover:bg-fg/[0.05] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60";

/**
 * An organisation, made and looked after in one place (docs/orgs.md): a name makes it, and the same
 * sheet then has its people. The rest of its settings are on its own page, a link away.
 */
export function OrgSheet() {
  const kept = useKept(useOrgSheet());
  const at = kept.value;
  const { orgs, status } = useOrgs();
  /** The one made in this sheet, which says what's next. */
  const [made, setMade] = useState<string | null>(null);
  const org = at?.org ? orgs.find((o) => o.id === at.org) : undefined;
  const name = org ? org.display_name || org.name : "";
  const under = at?.under ? orgs.find((o) => o.id === at.under) : undefined;
  // One they left, or that's gone, while its sheet was open.
  useEffect(() => {
    if (kept.open && at?.org && status === "ready" && !org) close();
  }, [kept.open, at, org, status]);
  return (
    <Dialog
      open={kept.open}
      onClose={close}
      onExited={() => (kept.onExited(), setMade(null))}
      className="w-[min(600px,100%)]"
      title={
        org ? (
          <span className="flex min-w-0 items-center gap-2.5">
            <Portrait name={org.name} size={24} org />
            <span className="truncate">{name}</span>
          </span>
        ) : (
          "New organisation"
        )
      }
      lead={!org ? (under ? `With a name and a page of its own, affiliated with ${under.display_name || under.name}.` : "Share projects and bots with other people.") : made === org.id ? "It's ready, and it has its own space. Now invite people, or do it later." : undefined}
      footer={
        org && (
          <>
            {managesOrg(org.role) && (
              <span className="-ml-2.5 mr-auto flex">
                <Link href={`/${org.name}?tab=settings`} onClick={close} className={go}>
                  All settings <ArrowUpRight className="size-3.5" />
                </Link>
              </span>
            )}
            <button type="button" onClick={close} className="h-8 rounded-lg bg-fg px-3.5 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90">
              Done
            </button>
          </>
        )
      }
    >
      {org ? (
        <People key={org.id} org={org} />
      ) : (
        <NewOrg
          key={kept.key}
          under={under}
          onMade={(o) => {
            setMade(o.id);
            setOrgSheet({ org: o.id });
            // To its own space, behind the sheet.
            goDesk(o.id);
          }}
        />
      )}
    </Dialog>
  );
}

function People({ org }: { org: Org }) {
  const [members, setMembers] = useState<OrgMember[] | null>(null);
  const [invites, setInvites] = useState<OrgInvite[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const manages = managesOrg(org.role);
  const reload = useCallback(async () => {
    const [m, i] = await Promise.all([orgsApi.members(org.id), manages ? orgsApi.invites(org.id).catch(() => []) : []]);
    setMembers(m);
    setInvites(i);
    setError(null);
  }, [org.id, manages]);
  const load = useCallback(() => void reload().catch((e: unknown) => setError(e instanceof Error ? e.message : String(e))), [reload]);
  useEffect(load, [load]);
  return (
    <div className="space-y-6">
      {manages && <Invitations org={org} invites={invites} reload={reload} brief />}
      {!members && error ? <LoadFailed what={`${org.name}'s members`} error={error} onRetry={() => (setError(null), load())} /> : <Members org={org} members={members} reload={reload} brief />}
      <Family org={org} manages={manages} />
    </div>
  );
}

/** The orgs it's affiliated with (docs/orgs.md), and making another: what each link does is in its settings. */
function Family({ org, manages }: { org: Org; manages: boolean }) {
  const { orgs } = useOrgs();
  const [at, setAt] = useState<Affiliated | null>(null);
  useEffect(() => {
    let live = true;
    orgsApi.affiliated(org.id).then(
      (a) => live && setAt(a),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [org.id]);
  if (!at) return null;
  const all = at.parent ? [at.parent] : at.orgs;
  const room = manages && !at.parent && (at.most === undefined || at.orgs.length < at.most);
  if (!all.length && !room) return null;
  return (
    <section aria-label="Affiliated organisations" className="rise">
      <h3 className="mb-2.5 text-[13px] font-medium">{at.parent ? "Affiliated with" : "Affiliated organisations"}</h3>
      <ul className="divide-y divide-line rounded-xl border border-line bg-panel">
        {all.map((o) => {
          const inside = (
            <>
              <Portrait name={o.name} size={24} org />
              <span className="min-w-0 truncate text-[13.5px] font-medium">{o.display_name || o.name}</span>
              <span className="ml-auto shrink-0 font-mono text-[12px] text-subtle">{o.name}</span>
            </>
          );
          const row = "flex h-11 w-full items-center gap-3 px-4 text-left outline-none transition-colors duration-150 hover:bg-fg/[0.03] focus-visible:ring-2 focus-visible:ring-accent/60 focus-visible:ring-inset";
          // One they're in opens here; another has its page.
          return <li key={o.org}>{orgs.some((x) => x.id === o.org) ? <button type="button" onClick={() => openOrg(o.org)} className={row}>{inside}</button> : <Link href={`/${o.name}`} onClick={close} className={row}>{inside}</Link>}</li>;
        })}
        {room && (
          <li>
            <button type="button" onClick={() => openNewAffiliated(org.id)} className="flex h-11 w-full items-center gap-3 px-4 text-[13px] text-muted outline-none transition-colors duration-150 hover:bg-fg/[0.03] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60 focus-visible:ring-inset">
              <Plus className="size-4" strokeWidth={1.5} /> New affiliated organisation
            </button>
          </li>
        )}
      </ul>
    </section>
  );
}
