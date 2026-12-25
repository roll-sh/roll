import { useMemo } from "react";
import { PRODUCTION } from "@/lib/apps-services";
import { lendTakes, type FileAccess } from "@/lib/linkable";
import { useProjectCan } from "@/lib/project-can";
import { manages } from "@/lib/workspace-members";
import { canDo, type ProjectCan, type ResourceKind, type WorkspaceProject } from "@/lib/workspace-api";
import { canOf, type Can, type CardKind } from "../resource/page";

type Action = Parameters<typeof canDo>[3];
/** What whoever looks may do on a project's canvas. rolld decides; this only leaves out what it would refuse. */
export type May = {
  /** Puts what there is already on the canvas, and takes things off. */
  arranges: boolean;
  /** Drags cards, for everybody. */
  moves: boolean;
  /** Has something to make here. What's made is put on the canvas, so that takes `moves` too. */
  adds: boolean;
  /** Makes one of this kind here. */
  makes: (kind: ResourceKind) => boolean;
  on: (key: string, action: Action, environment?: string) => boolean;
  /** Deploys an app there. Only Production asks for the right that's called so: elsewhere it's a change like another. */
  deploys: (key: string, environment: string) => boolean;
  /** The same, as its page asks it. */
  card: (kind: CardKind, key: string) => Can;
  /** Gives an app what signs in to something else. To a bucket: what only reads its files, where that's a choice, or `access`. */
  lends: (key: string, access?: FileAccess) => boolean;
  /** Makes one of this kind for an app: that gives the app what signs in to it, too. */
  joins: (kind: ResourceKind) => boolean;
  /** The server's whole answer, once it's here. */
  said?: ProjectCan;
  /** Asks the server again: it just refused something. */
  again: () => void;
};

/** As the server says it, for every card in one answer (docs/workspace.md, "What you may do here"). Until it's here, what their role says. `known`: an app can be let only read a bucket's files (`accessKnown`). */
export function useMay(project: WorkspaceProject, known = false): May {
  const { said, again } = useProjectCan(project);
  return useMemo(() => {
    const role = manages(project.role);
    const on: May["on"] = (key, action, environment) => {
      const answer = said && canDo(said, key, environment, action);
      return answer ? answer === "yes" || answer === "product" : role;
    };
    const moves = said ? said.project.arrange : role;
    // Roll code says itself who may add a repository.
    const makes: May["makes"] = (kind) => (said && kind !== "repo" ? said.project.create.includes(kind) : role);
    return {
      arranges: on("project", "write"),
      moves,
      adds: moves && (said ? said.project.create.length > 0 : role),
      makes,
      on,
      deploys: (key, environment) => on(key, environment === PRODUCTION ? "deploy" : "write", environment),
      card: (kind, key) => canOf(kind, project.role, said, key),
      lends: (key, access) => on(key, lendTakes(key.slice(0, key.indexOf(":")), known && access !== "write")),
      joins: (kind) => makes(kind) && (lendTakes(kind, known) === "reveal" || on("project", "admin")),
      said,
      again,
    };
  }, [said, project.role, again, known]);
}
