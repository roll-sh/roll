import { useCallback } from "react";
import { usePeople } from "@/components/secrets/people";
import type { Identity } from "@/lib/secrets-api";
import { useKnown } from "@/lib/known";
import { useOpenCard } from "../open";
import { read } from "./data";
import { useServices } from "./used";

/** Who did something, as the server names them (`usr_…`, `app:svc_…`), and what they are. */
export type Somebody = { name: string; is: "person" | "app" | "key" | "machine" | "roll" | "link" | "server"; you?: boolean };

/** Everybody and everything that can be in Activity, by the name they have here. */
export function useSomebody() {
  const { dir, me } = usePeople();
  const { project, can } = useOpenCard();
  const apps = useServices(project).value;
  // Only an admin is told which machines there are.
  const machines = useKnown<Identity[]>(can.manage ? `/v1/secrets/projects/${encodeURIComponent(project.id)}/identities` : null, { read: () => read(`/v1/secrets/projects/${encodeURIComponent(project.id)}/identities`) }).value;
  return useCallback(
    (who: string): Somebody => {
      if (me && who === me) return { name: "you", is: "person", you: true };
      const person = dir?.people.get(who);
      if (person) return { name: person.name, is: "person" };
      if (who.startsWith("usr_")) return { name: dir ? "somebody who left" : "…", is: "person" };
      const cut = who.search(/[: ]/);
      const [kind, id] = cut < 0 ? [who, ""] : [who.slice(0, cut), who.slice(cut + 1)];
      switch (kind) {
        case "operator":
          return { name: "the server's admin", is: "server" };
        case "app":
          return { name: apps?.find((a) => a.id === id)?.name ?? "an app", is: "app" };
        case "token":
          return { name: dir?.tokens.get(who) ?? "a token", is: "key" };
        case "identity":
          return { name: machines?.find((m) => m.id === id)?.name ?? "a machine", is: "machine" };
        case "gateway":
          return { name: "a gateway", is: "machine" };
        case "project":
          return { name: "another project", is: "machine" };
        case "share-link":
        case "request-link":
          return { name: "somebody with the link", is: "link" };
        case "roll":
        case "sync":
        case "backup":
        case "workspace":
        case "leak":
          return { name: "roll", is: "roll" };
        default:
          // A reader that says itself who it is, as a CI job does.
          return { name: who, is: "machine" };
      }
    },
    [dir, me, apps, machines],
  );
}

/** Somebody by the name they have here. */
export function useWho() {
  const somebody = useSomebody();
  return useCallback((who: string) => somebody(who).name, [somebody]);
}
