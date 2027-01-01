/**
 * Managing the gateway in one click (docs/code/gateway.md, "Moving it" and "Managing it"):
 *
 * - **Where it can go** (`moveTargets`): each of the owner's other machines, with why one can't
 *   take it (`hostProblem`), and a new sandbox.
 * - **Moving it** (`moveGateway`): a new sandbox rented and waited for first, as one click does
 *   (`rentHost`), then `POST …/gateway/move`. The relay does the rest: the old machine seals its
 *   accounts and keys to the new one, members join again, the old machine forgets it. Nothing
 *   secret passes through this page.
 * - **Updating it** (`updateRoute`): a gateway whose roll can't sign in to every provider
 *   (`gatewayBehind`). On a sandbox, one click moves it to a new sandbox, which has the current
 *   roll: from a roll too old to export, the relay carries its settings and nothing sealed, and the
 *   move's `left` names each key and sign-in to add again (`movedNotes` counts them). Only the
 *   gateway moves: the old sandbox's threads stay, said first (`otherWork`), and the sandbox is
 *   offered for deletion after. On the person's own machine: the command that updates roll there.
 * - **Removing it** (`removeModelAccess`): every machine leaves, the gateway goes from its machine
 *   (its accounts and keys with it), and the plan goes.
 */

import type { GatewayMoved, GatewayPlan, Machine, MachineId, Thread } from "./agents-api";
import { listNames } from "./agents-gateway";
import { hostProblem, RENTED_NAME, rentHost, stepWords, type AccessStep, type RentDeps } from "./model-access";

export interface MoveTarget {
  machine: Machine;
  /** Why it can't take the gateway now, or `null`. */
  problem: string | null;
}

/** The owner's machines the gateway could move to: the ones that can first, then by name. */
export function moveTargets(plan: GatewayPlan, machines: readonly Machine[]): MoveTarget[] {
  return machines
    .filter((m) => m.id !== plan.host)
    .map((machine) => ({ machine, problem: hostProblem(machine) }))
    .sort((a, b) => Number(!!a.problem) - Number(!!b.problem) || a.machine.name.localeCompare(b.machine.name));
}

export type MoveStep =
  | Extract<AccessStep, { step: "renting" | "starting" }>
  | { step: "moving"; to: string; id: MachineId }
  | { step: "done"; to: string; moved: GatewayMoved };

export interface MoveDeps extends RentDeps {
  move: (to: MachineId) => Promise<GatewayMoved>;
}

/**
 * Move the gateway to `to`, or to a new sandbox (`rented`: the one an earlier try rented, waited
 * for again). Throws what went wrong, in words; until the relay switched the plan, the gateway
 * keeps running where it was.
 */
export async function moveGateway(deps: MoveDeps, opts: { to?: MachineId; rented?: MachineId }, onStep: (s: MoveStep) => void, cancelled: () => boolean = () => false): Promise<GatewayMoved> {
  let to: Machine | undefined;
  if (opts.to) {
    to = (await deps.machines()).find((m) => m.id === opts.to);
    if (!to) throw new Error("That machine is gone.");
    const why = hostProblem(to);
    if (why) throw new Error(`${to.name} can't run it: ${why}`);
  } else {
    to = await rentHost(deps, opts.rented, onStep, cancelled, "the gateway can move to it once it's up");
  }
  onStep({ step: "moving", to: to.name, id: to.id });
  const moved = await deps.move(to.id);
  onStep({ step: "done", to: to.name, moved });
  return moved;
}

/** The move's step, in a few words: the detail beside "Moving the gateway…". */
export function moveWords(s: MoveStep): string {
  switch (s.step) {
    case "renting":
    case "starting":
      return stepWords(s);
    case "moving":
      return `Moving its accounts and keys to ${s.to}`;
    case "done":
      return "Done";
  }
}

/** Why a move from a roll too old to export left a key or a sign-in, word for word (agent-proto's `MOVE_OLD_KEY`, `MOVE_OLD_SIGNIN`). */
export const MOVE_OLD_KEY = "the old machine's roll was too old to move it: add it again";
export const MOVE_OLD_SIGNIN = "the old machine's roll was too old to move it: sign in again";

const count = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/**
 * What a finished move leaves to do, a line each: sign-ins and keys to set again, the old machine.
 * What a roll too old to export kept is counted ("2 API keys need adding again"), its names in brief.
 */
export function movedNotes(moved: GatewayMoved, from: string): string[] {
  const left = moved.left ?? [];
  const of = (why: string) => left.filter((l) => l.why === why).map((l) => l.what.replace(/'s key$/, ""));
  const keys = of(MOVE_OLD_KEY);
  const signins = of(MOVE_OLD_SIGNIN);
  const notes = [
    ...(keys.length ? [`${count(keys.length, "API key needs", "API keys need")} adding again: ${listNames(keys)}.`] : []),
    ...(signins.length ? [`${count(signins.length, "account needs", "accounts need")} signing in again: ${listNames(signins)}.`] : []),
    ...left.filter((l) => l.why !== MOVE_OLD_KEY && l.why !== MOVE_OLD_SIGNIN).map((l) => `${l.what}: ${l.why}`),
  ];
  if (!moved.wiped) notes.push(`${from} forgets the gateway as it next connects.`);
  return notes;
}

/** "Move your model access to acme?": what goes with it, and who stops using it (`others`: the organizations it was on in). */
export function handOverQuestion(org: string, others: readonly string[]): string {
  const too = others.length ? `, and so ${others.length === 1 ? "does" : "do"} ${listNames([...others])}` : "";
  return `Move your model access to ${org}? Its accounts, keys and address go to a new sandbox in ${org}, billed to ${org}, and ${org}’s admins can manage them. Your own space stops using it${too}. To use it in both, keep it here and turn ${org} on instead.`;
}

/** How the gateway on `host` gets the current roll: a new sandbox in one click, or the command to run on the person's own machine. */
export type UpdateRoute = { kind: "sandbox" } | { kind: "machine"; name: string };

export const updateRoute = (host: Machine): UpdateRoute => (host.sandbox ? { kind: "sandbox" } : { kind: "machine", name: host.name });

/** What else runs on `host` besides the gateway (its threads not archived), in words, or `null`: an update moves only the gateway. */
export function otherWork(host: Machine, threads: Iterable<{ machine: MachineId; value: Pick<Thread, "archived_at"> }>): string | null {
  let n = 0;
  for (const t of threads) if (t.machine === host.id && !t.value.archived_at) n++;
  return n ? count(n, "thread", "threads") : null;
}

/** "Update the gateway?" when the old sandbox has other work: only the gateway moves. */
export const updateQuestion = (host: Machine, work: string) =>
  `Update the gateway? It moves to a new sandbox with the current roll, billed to you. ${host.name} keeps its ${work}: only the gateway moves.`;

/** After an update: the old sandbox, offered for deletion (its threads go with it, when it has any). */
export const deleteOldQuestion = (host: Machine, work: string | null) =>
  `Delete the sandbox ${host.name} too? The gateway runs on the new one now${work ? `; its ${work} ${work.startsWith("1 ") ? "goes" : "go"} with it` : ""}. Deleting it stops what it costs.`;

export interface RemoveDeps {
  plan: GatewayPlan;
  leave: (machine: MachineId) => Promise<void>;
  /** `gateway.remove` on its machine, when it's connected (else the relay has it forget at its next hello). */
  removeOnHost: (() => Promise<void>) | null;
  removePlan: () => Promise<void>;
}

/** Every machine leaves, the gateway goes from its machine, then the plan. */
export async function removeModelAccess(deps: RemoveDeps): Promise<void> {
  for (const m of deps.plan.members ?? []) await deps.leave(m.machine);
  if (deps.removeOnHost) await deps.removeOnHost();
  await deps.removePlan();
}

/** "Remove model access?" with what goes, in words. */
export function removeQuestion(plan: GatewayPlan, host: Machine | undefined, name: (id: MachineId) => string): string {
  const users = (plan.members ?? []).filter((m) => m.machine !== plan.host).map((m) => name(m.machine));
  const who = users.length ? `${listNames(users)} stop${users.length === 1 ? "s" : ""} using it and go back to their own logins or keys. ` : "";
  return `Remove model access? ${who}${host?.name ?? "Its machine"} stops the gateway and signs out of every account on it: its sign-ins, keys, usage and log are deleted.`;
}

/** A sandbox one click rented for the gateway: offered for deletion once the gateway is gone. */
export const rentedForIt = (host: Machine | undefined) => !!host?.sandbox && host.name === RENTED_NAME;
