import { createContext, useContext, useEffect, useMemo, useState, type ReactNode } from "react";
import { accountsApi, useSession, type User } from "@/lib/accounts-api";
import { secretsApi } from "@/lib/secrets-api";
import { actorLabel, directory, type Directory } from "@/lib/secrets-people";
import { workspaceApi, type Member } from "@/lib/workspace-api";
import type { PickerOption } from "../agents/ui/picker";

/** How long one project's people are reused: every name on a page asks for them. */
const TTL_MS = 60_000;
type Parts = { members: Member[]; users: User[]; tokens: { id: string; name: string }[] };
const cache = new Map<string, { at: number; parts: Promise<Parts> }>();

/** One project's members, roll's accounts (an admin's) and its tokens, each left out when the caller can't list it. */
function parts(project: string, admin: boolean): Promise<Parts> {
  const key = `${project}|${admin}`;
  const hit = cache.get(key);
  if (hit && Date.now() - hit.at < TTL_MS) return hit.parts;
  const quiet = <T,>(p: Promise<T[]>) => p.catch(() => [] as T[]);
  const found = Promise.all([quiet(workspaceApi.members(project)), admin ? quiet(accountsApi.users()) : Promise.resolve([]), quiet(secretsApi(project).tokens())]).then(([members, users, tokens]) => ({ members, users, tokens }));
  cache.set(key, { at: Date.now(), parts: found });
  return found;
}

type Scope = { project: string; user?: User; ready: boolean };
const ScopeCtx = createContext<Scope | null>(null);

/** Where names are looked up: the open project, and who's signed in (the secrets surface wraps its views in it). */
export function PeopleScope({ project, children }: { project: string; children: ReactNode }) {
  const session = useSession();
  const user = session.status === "signed_in" ? session.user : undefined;
  const ready = session.status !== "loading";
  const scope = useMemo(() => ({ project, user, ready }), [project, user, ready]);
  return <ScopeCtx.Provider value={scope}>{children}</ScopeCtx.Provider>;
}

/** The people the dashboard can name in the open project, and who the caller is; null until loaded (and outside a scope). */
export function usePeople(): { dir: Directory | null; me?: string } {
  const scope = useContext(ScopeCtx);
  const [got, setGot] = useState<Parts | null>(null);
  const project = scope?.ready ? scope.project : null;
  const admin = !!scope?.user?.admin;
  useEffect(() => {
    if (!project) return;
    let live = true;
    parts(project, admin).then((p) => live && setGot(p));
    return () => {
      live = false;
    };
  }, [project, admin]);
  const user = scope?.user;
  const dir = useMemo(() => (got ? directory(got.members, got.users, got.tokens, user) : null), [got, user]);
  return { dir, me: user?.id };
}

/** An actor's name (the id on hover). */
export function useActorLabel(who: string) {
  const { dir, me } = usePeople();
  return actorLabel(who, dir, me);
}

/** Picker rows for actors: the operator, then the project's people, then its tokens. */
export function actorOptions(dir: Directory | null, me?: string): PickerOption[] {
  const people = [...(dir?.people.values() ?? [])].sort((a, b) => a.name.localeCompare(b.name));
  return [
    { id: "operator", label: "operator", hint: "roll's operator token", group: "roll" },
    ...people.map((p) => ({ id: p.id, label: p.id === me ? `${p.name} (you)` : p.name, hint: p.email ?? p.id, group: "People", icon: "user" })),
    ...[...(dir?.tokens ?? [])].map(([id, name]) => ({ id, label: name, hint: id, group: "Tokens" })),
  ];
}
