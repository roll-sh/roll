import { useCallback } from "react";
import { usePeople } from "@/components/secrets/people";
import { useProjectPeople } from "@/components/workspace/team";
import type { Person } from "@/components/workspace/team/people";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { useWorkspace } from "@/lib/workspace-store";
import type { Ask, Project } from "./data";
import { either } from "./words";

const holds = (w: Person["ways"][number], env: string) => !w.environments || w.environments.includes(env);
const isAdmin = (p: Person, env: string) => p.ways.some((w) => (w.role === "admin" || w.role === "owner") && holds(w, env));
const isNamed = (who: string, p: Person) =>
  who === p.user || (who.startsWith("group:") ? p.ways.some((w) => w.group === who.slice(6)) : who === "role:owner" ? p.ways.some((w) => w.role === "owner") : who.startsWith("role:"));
/** Who can say yes there, as the server counts it: its admins, and of them only those a rule names, if it names any. */
export const approversOf = (people: readonly Person[], env: string, named: readonly string[] = []) => people.filter((p) => !p.inactive && isAdmin(p, env) && (!named.length || named.some((n) => isNamed(n, p))));

/** The most approvals a change there can get, whoever asks for it: nobody's own counts. */
export function mostYes(people: readonly Person[], env: string, named: readonly string[] = []): number {
  const yes = approversOf(people, env, named);
  // Once it's protected, a developer changes things there only where their own environments name it.
  const others = people.some((p) => !p.inactive && !yes.includes(p) && (isAdmin(p, env) || p.ways.some((w) => w.role === "developer" && w.environments?.includes(env))));
  return others ? yes.length : Math.max(0, yes.length - 1);
}

/** Everybody in the project, once that's known. Where some of them can't be seen, nothing is said about who there is. */
export function useEverybody(project: string): readonly Person[] | undefined {
  const known = useWorkspace().projects.find((p) => p.id === project);
  const { people, unseen } = useProjectPeople(known ?? ({ id: project } as WorkspaceProject));
  return known && people?.length && !unseen.length ? people : undefined;
}

/** Whose yes something still waits for, by name; nothing while that isn't known. */
export function useWaitsFor(project: string, of: Pick<Project, "envs">) {
  const people = useEverybody(project);
  const { me } = usePeople();
  const { envs } = of;
  return useCallback(
    (a: Pick<Ask, "env" | "change" | "look">): string[] | undefined => {
      if (!people) return undefined;
      const { change: c, look } = a;
      const gates = c ? c.gates.filter((g) => g.approved < g.approvals) : [{ approvers: envs.find((e) => e.slug === a.env)?.approvers }];
      const out = new Set([c?.author ?? look?.person, ...(c?.reviews ?? []).filter((r) => r.verdict === "approve").map((r) => r.person ?? r.by)]);
      const who = new Set(gates.flatMap((g) => approversOf(people, a.env, g.approvers)));
      return [...who].filter((p) => !out.has(p.user)).map((p) => (p.user === me ? "you" : p.handle));
    },
    [people, me, envs],
  );
}
/** `Waiting for iris or maya`. */
export const sayWaits = (who: string[] | undefined) => (!who ? "Waiting for approval" : who.length ? `Waiting for ${either(who)}` : "Nobody else here can approve it");

/** What asking for a yes there means for whoever turns it on: whose it would wait for, and what nobody could approve. */
export function useWhoCould(project: string) {
  const people = useEverybody(project);
  const { me } = usePeople();
  return useCallback(
    (env: string, named?: readonly string[]) => {
      if (!people) return undefined;
      const yes = approversOf(people, env, named);
      return { most: mostYes(people, env, named), others: yes.filter((p) => p.user !== me).map((p) => p.handle), /** This person can approve what others change, and nobody theirs. */ alone: yes.length === 1 && yes[0].user === me };
    },
    [people, me],
  );
}
