import { useMemo } from "react";
import { namesOf } from "@/lib/workspace-history";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Who } from "../../resource/service/data";
import type { Did } from "./did";
import { useProjectPeople } from "./people";

/** Handles by id: everybody who's in, and whoever an event names. */
export function useNames(project: WorkspaceProject, did: readonly Did[]) {
  const { people } = useProjectPeople(project);
  return useMemo(() => namesOf((people ?? []).map((p) => ({ user: p.user, handle: p.handle })), did.flatMap((d) => ("event" in d ? [d.event] : []))), [people, did]);
}
/** Who did it, as the server names them. */
export function whoOf(actor: string | null, names: Map<string, string>): Who {
  if (!actor || actor === "operator") return { name: "roll", kind: "roll" };
  if (actor.startsWith("token:")) return { name: actor.slice(6), kind: "token" };
  if (actor.startsWith("git:")) return { name: actor.slice(4), kind: "person" };
  return { name: names.get(actor) ?? (actor.startsWith("usr_") ? "Somebody who left" : actor), kind: "person" };
}
/** Who has a problem, in a sentence. An admin isn't among the project's people, so `mine` is the handle of who looks. */
export function takerOf(by: string, names: Map<string, string>, me: string | undefined, mine?: string): { who: Who; name: string; me: boolean } {
  const who: Who = by === me && mine ? { name: mine, kind: "person" } : whoOf(by, names);
  return by === me ? { who, name: "You", me: true } : { who, name: by === "operator" ? "An admin" : who.name, me: false };
}
