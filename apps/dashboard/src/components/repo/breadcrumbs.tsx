import { Check, Copy } from "lucide-react";
import { Link } from "@/components/link";
import { useCopy } from "../ui";
import { treeHref } from "./paths";

const PART = "rounded px-1 py-0.5 text-muted outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:bg-fg/[0.06] focus-visible:text-fg";

/** `repo / dir / dir / file`: every part but the last goes to its folder, and the path copies whole. */
export function Breadcrumbs({ repo, rev, path }: { repo: string; rev: string; path: string }) {
  const name = repo.split("/")[1];
  const parts = path.split("/").filter(Boolean);
  const { copied, copy } = useCopy();
  return (
    <nav className="flex min-w-0 items-center overflow-x-auto scroll-fade-x font-mono text-[13px] whitespace-nowrap [scrollbar-width:none]" aria-label="Path">
      {parts.length === 0 ? (
        <span className="px-1 py-0.5 font-medium text-fg">{name}</span>
      ) : (
        <Link href={treeHref(repo, rev)} className={PART}>
          {name}
        </Link>
      )}
      {parts.map((p, i) => {
        const last = i === parts.length - 1;
        return (
          <span key={i} className="flex shrink-0 items-center">
            <span aria-hidden className="text-line-2 select-none">
              /
            </span>
            {last ? (
              <span className="px-1 py-0.5 font-medium text-fg">{p}</span>
            ) : (
              <Link href={treeHref(repo, rev, parts.slice(0, i + 1).join("/"))} className={PART}>
                {p}
              </Link>
            )}
          </span>
        );
      })}
      {parts.length > 0 && (
        <button
          type="button"
          onClick={() => copy("path", path)}
          aria-label="Copy the path"
          title="Copy the path"
          className="ml-1 grid size-6 shrink-0 place-items-center rounded-md text-subtle outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:bg-fg/[0.06] focus-visible:text-fg"
        >
          {copied === "path" ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
        </button>
      )}
    </nav>
  );
}
