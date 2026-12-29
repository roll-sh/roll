import { UsersRound } from "lucide-react";
import type { Whose } from "@/lib/org-scope";
import { Portrait } from "../repo/avatar";

/** The picture of whoever a project belongs to: an org's, the viewer's own, or people for someone else's. */
export function OwnerMark({ whose, size }: { whose: Whose; size: number }) {
  if (whose.name) return <Portrait name={whose.name} size={size} org={whose.kind === "org"} />;
  return (
    <span aria-hidden className="grid shrink-0 place-items-center rounded-full bg-panel-2 text-muted" style={{ width: size, height: size }}>
      <UsersRound strokeWidth={2} style={{ width: size * 0.7, height: size * 0.7 }} />
    </span>
  );
}
