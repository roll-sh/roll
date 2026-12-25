import type { ReactNode } from "react";
import { Portrait } from "@/components/repo/avatar";
import { useKnown } from "@/lib/known";
import type { Member, WorkspaceProject } from "@/lib/workspace-api";
import { membersPath, useProjectPeople } from "./people";
import { useMyId } from "./role";
import { list } from "./words";
import "./team.css";

/** After that somebody isn't new any more, whatever the project still lacks. */
const NEW = 14 * 86_400_000;

/**
 * In a project with nothing in it, for somebody who was let in lately: who invited them, who else is here, and what comes first. Mount it
 * only while the project is empty, so it's gone with the first thing in it. Whoever made the project, or whose inviter isn't here any more,
 * gets the `children` instead.
 */
export function Joined({ project, adds, children }: { project: WorkspaceProject; /** They may add things: where they do is right below. */ adds: boolean; children?: ReactNode }) {
  const me = useMyId();
  const members = useKnown<Member[]>(membersPath(project.id));
  const { people } = useProjectPeople(project);
  if (!members.value && !members.error) return null;
  const mine = members.value?.find((m) => m.user === me);
  const by = mine && mine.added_by !== me && Date.now() - mine.added_at < NEW ? members.value!.find((m) => m.user === mine.added_by) : undefined;
  if (!by) return children;
  const others = (people ?? []).filter((p) => p.user !== me && p.user !== by.user && !p.inactive).map((p) => p.handle);
  const too = others.length > 0 && `${list(others)} ${others.length > 1 ? "are" : "is"} in it too.`;
  return (
    <div className="tw-joined" data-adds={adds || undefined}>
      <Portrait name={by.handle} size={36} />
      <h2>
        {by.handle} invited you to {project.name}
      </h2>
      {adds ? (
        <p>{too || "It's still empty."} Add the first thing:</p>
      ) : (
        <>
          {too && <p>{too}</p>}
          <p>Nothing to look at yet. {by.handle} sees you've joined.</p>
        </>
      )}
    </div>
  );
}
