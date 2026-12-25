import type { WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { confirmAction, type Said } from "../confirm-dialog";
import { Admins } from "../resource/people";
import { text } from "./environment-rows";
import type { Guarded } from "./environments";
import { useProjectPeople } from "./team/people";
import { list } from "./team/words";

const either = new Intl.ListFormat("en-US", { type: "disjunction" });
/** What was said before a yes to a copy. It counts for that alone: another branch or one more app is asked again. */
export type Told = { name: string; branch: string; apps: readonly string[] };
export const stands = (told: Told | undefined, now: Told) => !!told && (!told.name || told.name === now.name) && told.branch === now.branch && now.apps.every((a) => told.apps.includes(a));

/** Asks before everything in a protected one goes into an environment, and says who can see it there. */
export const askCopy = (of: Guarded, { name, branch }: Pick<Told, "name" | "branch">, seen: string) => {
  const where = name || "the new environment";
  const open = of.apps.filter((a) => a.run.type === "web").map((a) => a.name);
  const parts: Said[] = [
    `Copy everything in ${of.what} to ${where}? Who can open the copy: ${seen}.${of.masked ? " Names, emails and whatever else looks like people's data are masked in it." : ""}`,
    "\n",
    `${open.length ? `Whoever visits ${either.format(open)} in ${where} sees what ${open.length > 1 ? "they show" : "it shows"} from it.` : ""}${branch ? ` Whoever pushes to the branch ${branch} can read it with their code.` : ""}`.trim(),
  ];
  return confirmAction(parts, { action: "Copy everything", danger: false });
};

/** Who can open a copy: a masked one is a developer's too, one that isn't is an admin's (docs/apps/README.md, "An environment's own data"). */
export function useSeen(project: WorkspaceProject) {
  const { people, unseen } = useProjectPeople(project);
  return ({ masked, what, elsewhere }: Pick<Guarded, "masked" | "what" | "elsewhere">) => {
    const names = people?.filter((p) => !p.inactive && (manages(p.ways[0].role) || (masked && p.ways[0].role === "developer"))).map((p) => p.handle) ?? [];
    const role = masked ? "admins and developers" : "admins";
    // Whoever can't be named is said all the same.
    return list([...(names.length ? [list(names)] : [`the ${role} of ${project.name}`]), ...(names.length ? unseen.map((u) => `${role} in ${u.replace(/^its /, "")}`) : []), ...(elsewhere ? [`whoever may open ${what} itself`] : [])]);
  };
}

type Props = {
  of: Guarded;
  now: Told;
  project: WorkspaceProject;
  /** Everything in it is copied. */
  whole: boolean;
  /** Left out where nothing can be chosen any more. */
  choose?: (told: Told | undefined) => void;
  busy: boolean;
};
/** One that's protected: it starts empty, or with everything in it once somebody who may open it said so. */
export function Protected({ of, now, project, whole, choose, busy }: Props) {
  const where = now.name || "the new environment";
  return (
    // As much is said of what else goes in unmasked.
    <p className={whole && !of.masked ? "text-fg" : undefined}>
      {whole ? `Everything in ${of.what} is copied to ${where}${of.masked ? ", with what looks like people's data masked" : ", unmasked"}.` : `${of.what} starts empty in ${where}, because it's protected.`}{" "}
      {choose &&
        (of.may ? (
          <Choice of={of} now={now} project={project} whole={whole} choose={choose} busy={busy} />
        ) : manages(project.role) ? (
          `Only somebody who may open ${of.what} itself can have it copied.`
        ) : (
          <>
            Only an admin can have it copied. <Admins project={project} />
          </>
        ))}
    </p>
  );
}

function Choice({ of, now, project, whole, choose, busy }: Props & { choose: NonNullable<Props["choose"]> }) {
  const seen = useSeen(project);
  return (
    <button type="button" className={text} disabled={busy} onClick={async () => (whole ? choose(undefined) : (await askCopy(of, now, seen(of))) && choose(now))}>
      {whole ? "Start it empty" : "Copy everything in it"}
    </button>
  );
}
