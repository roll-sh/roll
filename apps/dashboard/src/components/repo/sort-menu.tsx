import { ArrowDownUp } from "lucide-react";
import { Link } from "@/components/link";
import { SORTS, sortIn, withSort } from "@/lib/list-sort";
import { Dropdown } from "./dropdown";

/** A list's Sort menu (GitHub's): each order is the search's `sort:` qualifier, so the address,
 *  the search box and the API say the same. `href` makes a list's address from a search. */
export function SortMenu({ q, href, fallback }: { q: string | undefined; href: (q: string) => string; fallback: string }) {
  const current = sortIn(q);
  const name = SORTS.find((s) => s.value === current)?.label ?? fallback;
  return (
    <Dropdown
      align="end"
      panelClassName="w-56 !p-1.5"
      className="inline-flex h-8 items-center gap-1.5 rounded-lg px-2 text-[12.5px] whitespace-nowrap text-muted transition hover:bg-fg/[0.06] hover:text-fg"
      label={
        <>
          <ArrowDownUp className="size-3.5" strokeWidth={1.5} />
          Sort: <span className="text-fg">{name}</span>
        </>
      }
    >
      {(close) => (
        <div role="menu" aria-label="Sort by" className="space-y-0.5">
          {SORTS.map((s) => (
            <Link
              key={s.value}
              role="menuitemradio"
              aria-checked={s.value === current}
              href={href(withSort(q, s.value))}
              onClick={close}
              className={`block rounded-md px-2 py-1.5 text-[13px] transition-colors hover:bg-fg/[0.06] ${s.value === current ? "bg-fg/[0.06] text-fg" : "text-muted"}`}
            >
              {s.label}
            </Link>
          ))}
          {current && (
            <Link href={href(withSort(q, null))} onClick={close} className="block rounded-md px-2 py-1.5 text-[13px] text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg">
              {fallback}
            </Link>
          )}
        </div>
      )}
    </Dropdown>
  );
}
