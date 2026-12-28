import { ArrowLeft, type LucideIcon } from "lucide-react";
import { Link } from "@/components/link";
import { Skeleton } from "../loading";
import { navRow, SideScroll, Slot } from "./side-slide";

/** One place of what's opened. `go` is what a plain click does; the link is for a tab of its own. */
export type SideRow = { id: string; name: string; icon: LucideIcon; href: string; here?: boolean; count?: number; go?: () => void };
/** What the sidebar holds while something is opened: its places, and the way back to where it was opened from. */
export type Inside = { label: string; back: { name: string; href: string; go?: () => void }; groups: readonly (readonly SideRow[])[] };

const plain = (e: React.MouseEvent) => e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey;
const click = (go?: () => void) =>
  go &&
  ((e: React.MouseEvent) => {
    if (!plain(e)) return;
    e.preventDefault();
    go();
  });

/** An opened thing's places. What opens it brings them, so Home loads without. */
export function Places({ label, back, groups }: Inside) {
  return (
    <SideScroll keep={groups.flat()[0]?.href ?? label}>
      <Link href={back.href} onClick={click(back.go)} data-goes="" aria-label={`Back to ${back.name || "the project"}`} title={`Back to ${back.name || "the project"}`} className={`${navRow(false)} shrink-0 font-medium`}>
        <Slot>
          <ArrowLeft className="size-4" />
        </Slot>
        {back.name ? <span className="truncate">{back.name}</span> : <Skeleton className="h-2.5 w-20" />}
      </Link>
      <nav aria-label={label} className="mt-4 flex flex-col gap-4">
        {groups
          .filter((g) => g.length)
          .map((g) => (
            <div key={g[0].id} className="flex flex-col gap-0.5">
              {g.map(({ id, name, icon: Icon, href, here, count, go }) => (
                <Link key={id} href={href} onClick={click(go)} data-goes="" aria-current={here ? "page" : undefined} className={navRow(!!here)}>
                  <Slot>
                    <Icon className="size-4" />
                  </Slot>
                  <span className="truncate">{name}</span>
                  {!!count && <span className="ml-auto font-mono text-[11px] text-muted tabular-nums">{count.toLocaleString("en-US")}</span>}
                </Link>
              ))}
            </div>
          ))}
      </nav>
    </SideScroll>
  );
}
