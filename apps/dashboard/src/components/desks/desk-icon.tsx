import { Layers, Plus, UserRound } from "lucide-react";
import { Suspense, type CSSProperties } from "react";
import { useSession } from "@/lib/accounts-session";
import { begun, NEW, type Desk } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { onDemand } from "../on-demand";
import { Portrait } from "../repo/avatar";
import { LetterMark } from "../workspace/owner-mark";

/** There are many, and most people's first load needs none. */
const DrawnIcon = onDemand(() => import("./desk-icons").then((m) => m.DrawnIcon));

/** Who's here, for the picture of a desk that holds their own things. */
export function useMyHandle(): string {
  const session = useSession();
  return (session.status === "signed_in" ? session.user.handle : "") || "Personal";
}

/** What a desk looks like: the picture, the emoji or the icon picked for it, else its one org's picture (or the person's own). */
export function DeskIcon({ desk, size = 16 }: { desk: Desk; size?: number }) {
  const { orgs } = useOrgs();
  const me = useMyHandle();
  const look = { width: size, height: size, color: desk.color && `var(--id-${desk.color})` };
  if (desk.image) return <img aria-hidden src={desk.image} alt="" draggable={false} className="shrink-0 rounded-[25%] object-cover" style={{ width: size + 2, height: size + 2 }} />;
  if (desk.emoji)
    return (
      <span aria-hidden className="grid shrink-0 place-items-center leading-none" style={{ width: size, height: size, fontSize: size * 0.94 }}>
        {desk.emoji}
      </span>
    );
  if (desk.icon)
    return (
      <Suspense fallback={<span className="shrink-0" style={{ width: size, height: size }} />}>
        <DrawnIcon name={desk.icon} style={look} strokeWidth={size > 32 ? 1.25 : 1.5} />
      </Suspense>
    );
  const only = desk.all.length === 1 ? desk.all[0] : null;
  // As small as a line of text a portrait's dots all look the same: a person, or the org's letter.
  const small = size < 20;
  if (only === "personal") return small ? <UserRound aria-hidden style={look} className="shrink-0" /> : <Portrait name={me} size={size + 2} />;
  const org = orgs.find((o) => o.id === only);
  if (org && small) return <LetterMark name={org.display_name || org.name} size={size} style={look} />;
  if (org) return <Portrait name={org.name} size={size + 2} org />;
  const Other = desk.id === NEW && !begun(desk) ? Plus : Layers;
  return <Other aria-hidden style={look} className="shrink-0" strokeWidth={size > 32 ? 1.25 : 1.5} />;
}

/** How much of a temporary desk's time is left: a ring around its icon that gets shorter. */
export function LifeRing({ desk, className = "" }: { desk: Desk; className?: string }) {
  if (!desk.life) return null;
  const left = Math.max(0.04, Math.min(1, (desk.life.to - Date.now()) / Math.max(1, desk.life.to - desk.life.from)));
  return (
    <svg aria-hidden viewBox="0 0 28 28" className={`pointer-events-none absolute inset-0 size-full -rotate-90 ${className}`} fill="none" stroke="currentColor" strokeWidth="1.25" strokeLinecap="round">
      <circle cx="14" cy="14" r="12.75" className="opacity-20" />
      <circle cx="14" cy="14" r="12.75" pathLength="1" strokeDasharray="1" style={{ strokeDashoffset: 1 - left } as CSSProperties} />
    </svg>
  );
}
