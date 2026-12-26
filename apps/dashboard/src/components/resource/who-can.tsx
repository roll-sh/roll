import { useMemo, useState, type MouseEvent } from "react";
import { Building2, KeyRound, Plug, Server, Workflow } from "lucide-react";
import { agentMark } from "@/components/access/agent-mark";
import { Portrait } from "@/components/repo/avatar";
import { openTeam, useProjectPeople } from "@/components/workspace/team";
import type { Action, Reach, ReachLine } from "@/lib/access-api";
import { useSession } from "@/lib/accounts-session";
import { useKnown } from "@/lib/known";
import { ApiError } from "@/lib/roll-api";
import { agoMs } from "@/lib/time";
import type { RoleRules } from "@/lib/workspace-api";
import { KIND_PRODUCT } from "@/lib/workspace-resources";
import { usePageAddress } from "./address";
import { useOpenCard } from "./open";
import { OnlyRoll } from "./people";
import { ACTIONS, canOf, type CardKind, type Right } from "./page";
import { Line, Lines, Setting } from "./settings";
import { AppLink } from "./used-by";
import { whoOf } from "./who";

const lists = new Intl.ListFormat("en-US");
const FOLD = 6;
const productOf = (kind: CardKind) => (kind === "secrets" ? "secrets" : KIND_PRODUCT[kind]);
/** Everybody and everything that may do it, as rolld decides it: the people and the keys are one answer. */
export function useReach(action: Action, environment?: string, asks = true) {
  const { card } = useOpenCard();
  const q = new URLSearchParams({ product: productOf(card.kind), resource: card.ref, action, ...(environment && { environment }), limit: "500" });
  return useKnown<Reach>(asks ? `/v1/access/reach?${q}` : null);
}

/** Whether a role in the project lets anybody into this kind yet. Undefined until it's read. */
export function useRolesCount() {
  return useRoles().count;
}
function useRoles() {
  const { kind } = useOpenCard().card;
  const { value, error } = useKnown<RoleRules>("/v1/workspace/roles");
  return { count: value?.products.includes(productOf(kind)), error };
}

type Props = {
  /** What they may: "Open its rows, run SQL and get its password". */
  name: string;
  /** What everybody else in the project still sees: "its tables without their rows, its numbers, and how long its queries take". */
  others?: string;
  right?: Right;
  /** Of what has environments, the one it's about: a developer may do in Staging what they may not in Production. */
  environment?: string;
};
/** Who may do it, by name, and where that's changed: a role is the whole project's. */
export function WhoCan({ name, others, right = "contents", environment }: Props) {
  const { card, project } = useOpenCard();
  const { people, unseen, error, again } = useProjectPeople(project);
  // Where a role in a project counts for nothing yet, everyone else in it sees nothing, and its admins can't either.
  const { count: counts, error: unsure } = useRoles();
  // Then roll has no answer to who may, so it isn't asked.
  const reach = useReach(ACTIONS[right], environment, counts ?? !!unsure);
  const session = useSession();
  const me = session.status === "signed_in" ? session.user.id : undefined;
  const [all, setAll] = useState(false);
  const { may, not, hidden } = useMemo(() => whoOf({ people, reach: reach.value, project: project.id, sure: (role) => canOf(card.kind, role)[right] }), [people, reach.value, project.id, card.kind, right]);
  const named = not.length > 4 ? [...not.slice(0, 3), `${not.length - 3} others`] : not;
  const refused = reach.error instanceof ApiError && reach.error.status === 403;
  const here = people && (reach.value || refused);
  const wrong = error ?? (refused ? undefined : reach.error);
  // In no project, so there's nobody to name.
  if (!project.id) return null;
  if (counts === false) {
    return (
      <Setting name={name}>
        <Lines>
          <Line>
            <span data-wide><OnlyRoll /></span>
          </Line>
        </Lines>
      </Setting>
    );
  }
  return (
    <Setting
      name={name}
      hint={counts && others && `Everyone else in ${project.name} sees ${others}.`}
      control={
        <button type="button" className="ls-button" onClick={(e) => openTeam({ what: "people" }, e.currentTarget)}>
          People in {project.name}
        </button>
      }
    >
      <Lines>
        {here && (all ? may : may.slice(0, FOLD)).map((p) => (
          <Line key={p.user}>
            <Portrait name={p.handle} size={22} />
            <b>{p.handle}</b>
            {p.user === me && <span>You</span>}
            <span className="ls-gap" />
            {p.asks && <span>Asks first</span>}
            {p.through && <span className="ls-less">through {p.through}</span>}
            <span>{p.role.replace(/^./, (c) => c.toUpperCase())}</span>
          </Line>
        ))}
        {here && may.length > FOLD && !all && (
          <button type="button" className="ls-add" onClick={() => setAll(true)}>
            Show {may.length - FOLD} more
          </button>
        )}
        {here && reach.value?.never && <Line><span data-wide>Refused by a guardrail: {reach.value.never.text}</span></Line>}
        {here && not.length > 0 && <Line><span data-wide>{lists.format(named)} can't</span></Line>}
        {here && hidden && <Line><span data-wide>Only admins see who else can</span></Line>}
        {here && unseen.length > 0 && <Line><span data-wide>You can't see who's in {lists.format(unseen)}</span></Line>}
        {!here && (
          <Line>
            <span>{wrong ? "Couldn't read who can" : "Looking…"}</span>
            {wrong && (
              <button type="button" className="ls-button" data-quiet onClick={() => void Promise.all([again(), reach.again()])}>
                Try again
              </button>
            )}
          </Line>
        )}
      </Lines>
    </Setting>
  );
}

/** Everything that isn't a person or one of the project's apps and may do the same: keys, agents, a CI. */
const KEYS = { token: KeyRound, oauth: Plug, machine_client: Server, enterprise_app: Building2, workload: Workflow } as const;
const isKey = (l: ReachLine): l is ReachLine & { kind: keyof typeof KEYS } => l.kind in KEYS;
const ACCESS = "/dashboard/access";
/** The keys that may do it. A project's admin sees those that come through it, everybody else only their own. */
export function KeysThatCan({ name = "Keys and agents that can too", action = "reveal", environment }: { /** Where it isn't under who else can. */ name?: string; action?: Action; environment?: string }) {
  const { leave } = usePageAddress();
  const { project } = useOpenCard();
  const { value, error, again } = useReach(action, environment);
  const [all, setAll] = useState(false);
  const keys = value?.lines.filter(isKey).sort((a, b) => (b.last_used_at ?? 0) - (a.last_used_at ?? 0)) ?? [];
  const mine = value?.seen === "own";
  const refused = error instanceof ApiError && error.status === 403;
  const go = (href: string) => ({
    href,
    onClick: (e: MouseEvent) => {
      if (e.metaKey || e.ctrlKey || e.shiftKey) return;
      e.preventDefault();
      leave(href);
    },
  });
  return (
    <Setting name={name} control={<a className="ls-button" {...go(ACCESS)}>Connections</a>}>
      <Lines>
        {(all ? keys : keys.slice(0, FOLD)).map((k) => {
          const Icon = (!k.private && agentMark(k.name)) || KEYS[k.kind];
          return (
            <Line key={k.id}>
              <Icon />
              {k.private ? <span data-wide>A key of {k.handle ?? "somebody"}'s</span> : k.kind === "token" ? <a className="rp-app" data-wide {...go(`${ACCESS}/tokens/${k.id}`)}>{k.name}</a> : <b data-wide>{k.name}</b>}
              {k.handle && !k.private && <span className="ls-less">{k.handle}'s</span>}
              <span className="ls-gap" />
              {k.outcome === "ask" && <span>Asks first</span>}
              <span>{k.last_used_at ? `Used ${agoMs(k.last_used_at)}` : "Never used"}</span>
            </Line>
          );
        })}
        {keys.length > FOLD && !all && (
          <button type="button" className="ls-add" onClick={() => setAll(true)}>
            Show {keys.length - FOLD} more
          </button>
        )}
        {value && !mine && !keys.length && <Line><span data-wide>None{value.outside && project.id && " in this project"}</span></Line>}
        {value?.outside && !mine && (
          <Line>
            <span data-wide>{project.id ? "Others outside this project can too" : "Others can too"}</span>
          </Line>
        )}
        {(mine || refused) && (
          <Line>
            <span data-wide>{keys.length ? "These are yours. Others here may have keys too" : "None of yours. Others here may have keys"}</span>
          </Line>
        )}
        {!value && !refused && (
          <Line>
            <span>{error ? "Couldn't read which keys can" : "Looking…"}</span>
            {error && (
              <button type="button" className="ls-button" data-quiet onClick={() => void again()}>
                Try again
              </button>
            )}
          </Line>
        )}
      </Lines>
    </Setting>
  );
}

/** The apps that have what's needed to connect. Nothing where none does. */
export function AppsThatCan({ name = "Apps that use it", more = [] }: { name?: string; /** Those the project's canvas doesn't show. */ more?: { id: string; name: string }[] }) {
  const { usedBy } = useOpenCard();
  if (!usedBy.length && !more.length) return null;
  return (
    <Setting name={name}>
      <Lines>
        {usedBy.map((app) => (
          <Line key={app.id}>
            <AppLink {...app} />
            <span className="ls-gap" />
            <span>{app.environment.replace(/^./, (c) => c.toUpperCase())}</span>
          </Line>
        ))}
        {more.map((app) => (
          <Line key={app.id}>
            <b data-wide>{app.name}</b>
            <span className="ls-gap" />
            <span>Has a key here</span>
          </Line>
        ))}
      </Lines>
    </Setting>
  );
}
