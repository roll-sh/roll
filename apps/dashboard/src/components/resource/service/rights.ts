import { PRODUCTION } from "@/lib/apps-services";
import { managesOrg, type Org } from "@/lib/orgs-api";
import type { Can } from "../page";
import type { Env } from "./data";

/** What somebody may do to one environment of a service, as rolld says it for this card. */
export type Rights = {
  /** Deploy, go back, restart, its variables and settings. */
  deploy: boolean;
  /** Deploy while deploys are stopped. */
  past: boolean;
  /** Open a variable's value. */
  values: boolean;
  /** The service's own settings, which every environment runs with. */
  service: boolean;
  /** Moving and deleting it. */
  manage: boolean;
  /** Into a running instance: a shell, its files, a tunnel. It shows what's stored there too. */
  inside: boolean;
  /** Run a command in it, or code that isn't its source's. In Production that could show a value, so it takes both there. */
  run: boolean;
  /** Take a problem: whoever may change this environment. */
  answer: boolean;
};
/** The environment that's on screen, as the frame asks for it. Undefined until it's read, and then it's what holds in all of them. */
export const placeOf = (e: Pick<Env, "name"> | undefined) => e && { name: e.name };
export function rightsOf(can: Can, e: Pick<Env, "name"> | undefined): Rights {
  const here = can.in(placeOf(e));
  return { deploy: here.change, past: here.change && here.manage, answer: here.change, values: here.contents, run: here.change && (e?.name !== PRODUCTION || here.contents), inside: here.manage && here.contents, service: can.change, manage: can.manage };
}

/**
 * Whether somebody may give away what's in a project: an organisation's owners and admins, a person
 * their own, and roll's own only its admins. Managing the project isn't enough, since its owner would
 * lose it. Until it's known whose it is and who's looking, no.
 */
export function givesAway(owner: string | undefined, me: { id: string; admin?: boolean } | "operator" | undefined, orgs: readonly Pick<Org, "id" | "role">[]): boolean {
  if (!me) return false;
  if (me === "operator" || me.admin) return true;
  const org = orgs.find((o) => o.id === owner);
  return org ? managesOrg(org.role) : !!owner && owner === me.id;
}
