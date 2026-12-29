import { UserRound, UsersRound } from "lucide-react";
import type { CSSProperties } from "react";
import type { Whose } from "@/lib/org-scope";
import { Portrait } from "../repo/avatar";

/** An organisation as small as a line of text, where a portrait's dots all look the same: its letter. */
export function LetterMark({ name, size, style }: { name: string; size: number; style?: CSSProperties }) {
  return (
    <span aria-hidden className="grid shrink-0 place-items-center rounded-[4.5px] border border-current/55 font-mono leading-none font-semibold uppercase" style={{ ...style, width: size + 1, height: size + 1, fontSize: size * 0.62 }}>
      {name.slice(0, 1)}
    </span>
  );
}

/** The picture of whoever a project belongs to: an org's, the viewer's own, or people for someone else's. */
export function OwnerMark({ whose, size }: { whose: Whose; size: number }) {
  if (size < 16 && whose.kind === "org") return <LetterMark name={whose.label} size={size} />;
  if (size < 16 && whose.kind === "me") return <UserRound aria-hidden className="shrink-0" style={{ width: size + 1, height: size + 1 }} />;
  if (whose.name) return <Portrait name={whose.name} size={size} org={whose.kind === "org"} />;
  return (
    <span aria-hidden className="grid shrink-0 place-items-center rounded-full bg-panel-2 text-muted" style={{ width: size, height: size }}>
      <UsersRound strokeWidth={2} style={{ width: size * 0.7, height: size * 0.7 }} />
    </span>
  );
}
