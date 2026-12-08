import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { KindIcon, TagChip } from "@/components/packages/shared";
import type { Repo } from "@/lib/code-api";
import { KIND_LABEL, packageHref, viewerPackages, type PackageSummary } from "@/lib/packages-api";

/** How many packages the rail lists before the owner's Packages tab takes over. */
const SHOWN = 5;

/**
 * The packages built from this repository (the ones linked to it that the viewer can read), in the
 * repo page's rail. Nothing at all when there are none, or where this roll runs no registry.
 */
export function RepoPackages({ repo }: { repo: Pick<Repo, "owner" | "name" | "full_name"> }) {
  const [rows, setRows] = useState<PackageSummary[]>([]);
  useEffect(() => {
    let live = true;
    viewerPackages.forRepo(repo.owner, repo.name).then(
      (r) => live && setRows(r),
      // An extra on the repo's page: a read that fails shows nothing rather than an error.
      () => {},
    );
    return () => {
      live = false;
    };
  }, [repo.owner, repo.name]);
  if (rows.length === 0) return null;
  return (
    <section className="rise">
      <h2 className="flex items-baseline justify-between text-[13px] font-semibold tracking-[-0.01em]">
        Packages <span className="font-mono text-[11px] font-normal text-subtle tabular-nums">{rows.length}</span>
      </h2>
      <ul className="mt-2.5 -mx-2">
        {rows.slice(0, SHOWN).map((p) => (
          <li key={p.id}>
            <Link
              href={packageHref(p.owner, p.name)}
              className="flex items-center gap-2.5 rounded-lg px-2 py-1.5 outline-none transition-colors duration-150 hover:bg-fg/[0.06] focus-visible:ring-2 focus-visible:ring-accent/70"
            >
              <span className="text-muted" title={KIND_LABEL[p.kind]}>
                <KindIcon kind={p.kind} />
              </span>
              <span className="min-w-0 flex-1 truncate font-medium">{p.name}</span>
              {p.latest && <TagChip tag={p.latest.tag} />}
            </Link>
          </li>
        ))}
      </ul>
      {rows.length > SHOWN && (
        <p className="mt-2">
          <Link href={`/${repo.owner}?tab=packages`} className="text-accent hover:underline">
            All of {repo.owner}&apos;s packages
          </Link>
        </p>
      )}
    </section>
  );
}
