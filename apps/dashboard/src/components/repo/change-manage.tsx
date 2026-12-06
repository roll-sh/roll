import type { ReactNode } from "react";
import { CodeChange } from "../code/changes";
import { InPublicFrame } from "../code/shell";

/**
 * A change as a signed-in viewer works it (review threads and the composer, Land or the queue,
 * blockers' fixes, roll's reviewer), inside the repo's public page instead of the dashboard's
 * shell. Loaded when the viewer is known, so readers never download it; until it has read the
 * change, `loading` (the page as everyone reads it) stays on screen.
 */
export default function ChangeManage({ repo, number, loading }: { repo: string; number: string; loading: ReactNode }) {
  return (
    <InPublicFrame value={{ loading }}>
      <CodeChange fullName={repo} id={number} />
    </InPublicFrame>
  );
}
