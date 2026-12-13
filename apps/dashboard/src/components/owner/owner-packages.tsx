import { useNavigate } from "@tanstack/react-router";
import { BookMarked, Download, HardDrive, Search, Trash2, Undo2 } from "lucide-react";
import { useEffect, useState } from "react";
import { Select } from "@/components/agents/ui/select";
import { VisibilityBadge } from "@/components/code/shared";
import { Link } from "@/components/link";
import { Command, KindIcon, ShowMore, TagChip, usePages } from "@/components/packages/shared";
import { btn, Connecting, LoadError } from "@/components/ui";
import {
  KIND_LABEL,
  PACKAGE_KINDS,
  packageHref,
  packagesApi,
  packagesQuery,
  pullCommand,
  type OwnerPackages,
  type PackageKind,
  type PackagesFilter,
  type PackagesInfo,
  type PackageSort,
  type PackageSummary,
} from "@/lib/packages-api";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { agoMs } from "@/lib/time";
import { Empty } from "./owner-repos";

const SORTS: { value: PackageSort; label: string }[] = [
  { value: "updated", label: "Sort: last pushed" },
  { value: "name", label: "Name" },
  { value: "pulls", label: "Pulls" },
];
/** The Kind filter's "all": the list can't hold an empty value. */
const ANY = "\u0000any";
const select = "h-8 w-auto min-w-0 font-medium";

/**
 * An owner's packages (`/<owner>?tab=packages`): what they've pushed to roll's registry, newest
 * push first, with a search, a kind and an order kept in the URL. Everyone sees the public ones;
 * the owner's people see theirs too, and its managers the storage they use and the trash.
 */
export function OwnerPackagesTab({ owner, summary, filter, member }: { owner: string; summary: OwnerPackages; filter: PackagesFilter; member: boolean }) {
  const navigate = useNavigate();
  const [q, setQ] = useState(filter.q);
  useEffect(() => setQ(filter.q), [filter.q]);
  const go = (f: PackagesFilter) => void navigate({ href: `/${owner}${packagesQuery(f)}`, replace: true, resetScroll: false });
  // The search box writes the URL once typing pauses.
  useEffect(() => {
    if (q.trim() === filter.q) return;
    const t = setTimeout(() => go({ ...filter, q: q.trim() }), 200);
    return () => clearTimeout(t);
  }, [q]);

  const trash = filter.trash && summary.can_manage;
  const pages = usePages<PackageSummary>(`${owner}|${filter.q}|${filter.kind}|${filter.sort}|${trash}`, (after) =>
    packagesApi.list(owner, { q: filter.q || undefined, kind: filter.kind || undefined, sort: filter.sort, deleted: trash || undefined, limit: 30, after }),
  );
  const [now] = useState(() => Date.now());
  const filtered = Boolean(filter.q || filter.kind);

  return (
    <section>
      <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
        <label className="relative min-w-0 flex-1">
          <span className="sr-only">Find a package</span>
          <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-subtle" />
          <input
            type="search"
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder="Find a package…"
            className="h-8 w-full rounded-lg border border-line-2 bg-bg pr-2 pl-8 text-[13px] text-fg outline-none placeholder:text-subtle focus-visible:border-accent"
          />
        </label>
        <div className="flex flex-wrap gap-2">
          <Select
            label="Kind"
            className={select}
            value={filter.kind || ANY}
            onChange={(k) => go({ ...filter, kind: k === ANY ? "" : (k as PackageKind) })}
            options={[{ value: ANY, label: "Kind: all" }, ...PACKAGE_KINDS.map((k) => ({ value: k as string, label: KIND_LABEL[k] }))]}
          />
          <Select label="Sort" className={select} value={filter.sort} onChange={(sort) => go({ ...filter, sort })} options={SORTS} />
        </div>
      </div>

      {summary.can_manage && (
        <p className="mt-4 flex flex-wrap items-center gap-x-4 gap-y-1 text-[12.5px] text-muted">
          {summary.stored_bytes !== null && (
            <span className="flex items-center gap-1.5" title="What this owner's packages store, each layer counted once">
              <HardDrive className="size-3.5" />
              <span className="font-mono text-fg tabular-nums">{formatBytes(summary.stored_bytes)}</span> stored
            </span>
          )}
          <Link href={`/${owner}${packagesQuery({ ...filter, trash: !trash })}`} className="flex items-center gap-1.5 text-accent hover:underline">
            {trash ? (
              "Back to packages"
            ) : (
              <>
                <Trash2 className="size-3.5" /> Trash
              </>
            )}
          </Link>
        </p>
      )}
      {filtered && pages.rows && (
        <p className="mt-4 flex flex-wrap items-center gap-x-3 text-[13px] text-muted">
          <span>
            {pages.rows.length === 0 ? "Nothing" : pages.more ? "Results" : `${pages.rows.length} result${pages.rows.length === 1 ? "" : "s"}`}
            {filter.q && (
              <>
                {" "}
                for <span className="text-fg">&ldquo;{filter.q}&rdquo;</span>
              </>
            )}
          </span>
          <Link href={`/${owner}${packagesQuery({ q: "", kind: "", sort: filter.sort, trash })}`} className="text-accent hover:underline">
            Clear filter
          </Link>
        </p>
      )}

      <div className="mt-4">
        {pages.error ? (
          <LoadError what="packages" error={pages.error} onRetry={pages.reload} className="rounded-xl border border-line px-5 py-4" />
        ) : !pages.rows ? (
          <Connecting shape="lines" rows={4} label="Loading packages…" />
        ) : pages.rows.length === 0 ? (
          trash ? (
            <Empty>The trash is empty. A deleted package waits here before it&apos;s gone for good.</Empty>
          ) : filtered ? (
            <Empty>No package matches.</Empty>
          ) : (
            <FirstPush owner={owner} member={member} />
          )
        ) : trash ? (
          <TrashList owner={owner} rows={pages.rows} now={now} onChange={pages.reload} />
        ) : (
          <PackageList rows={pages.rows} now={now} />
        )}
        <ShowMore pages={pages} what="packages" />
      </div>
    </section>
  );
}

/**
 * Packages as open rows, like repositories: the name, whether the world reads it and what it is;
 * under that the newest tag, its size, its pulls, the repo it's built from and its last push. At
 * the row's end, the command that pulls it.
 */
export function PackageList({ rows, now, full = false }: { rows: PackageSummary[]; now: number; full?: boolean }) {
  return (
    <ul className="border-t border-line">
      {rows.map((p) => (
        <li key={p.id} className="flex items-start gap-6 border-b border-line py-5">
          <div className="min-w-0 flex-1">
            <h3 className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
              <span className="text-muted" title={KIND_LABEL[p.kind]}>
                <KindIcon kind={p.kind} className="size-[18px]" />
              </span>
              <Link
                href={packageHref(p.owner, p.name)}
                className="min-w-0 truncate text-[17px] leading-tight font-semibold tracking-[-0.03em] text-accent underline-offset-[3px] outline-none hover:underline focus-visible:underline"
              >
                {full && <span className="font-normal">{p.owner}/</span>}
                {p.name}
              </Link>
              <VisibilityBadge visibility={p.visibility} />
              {p.kind !== "container" && <span className="rounded-full border border-line px-2 py-0.5 text-[11px] font-normal tracking-normal text-muted">{KIND_LABEL[p.kind]}</span>}
            </h3>
            {p.description && <p className="mt-1.5 line-clamp-2 max-w-[72ch] text-[13.5px] leading-relaxed text-pretty text-muted">{p.description}</p>}
            <p className="mt-2.5 flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[12.5px] text-muted">
              {p.latest ? <TagChip tag={p.latest.tag} /> : <span className="text-subtle">No tags</span>}
              <span className="font-mono tabular-nums" title="Every layer the package keeps, counted once">
                {formatBytes(p.size_bytes)}
              </span>
              {p.pulls > 0 && (
                <span className="flex items-center gap-1" title={`${p.pulls.toLocaleString("en-US")} pulls, ${p.pulls_30d.toLocaleString("en-US")} in the last 30 days`}>
                  <Download className="size-3.5" />
                  <span className="font-mono tabular-nums">{formatCount(p.pulls)}</span>
                </span>
              )}
              {p.repo && (
                <Link href={`/${p.repo.full_name}`} className="flex min-w-0 items-center gap-1 hover:text-fg" title="The repository it's built from">
                  <BookMarked className="size-3.5 shrink-0" />
                  <span className="truncate">{p.repo.full_name}</span>
                </Link>
              )}
              <span>Pushed {agoMs(p.updated_at, now)}</span>
            </p>
          </div>
          {p.latest && (
            <div className="w-[22rem] shrink-0 max-lg:hidden xl:w-[26rem]">
              <Command command={pullCommand(p)} label={`Copy the command that pulls ${p.full_name}`} />
            </div>
          )}
        </li>
      ))}
    </ul>
  );
}

/** The trash: each deleted package, when it goes for good, and Restore. */
function TrashList({ owner, rows, now, onChange }: { owner: string; rows: PackageSummary[]; now: number; onChange: () => void }) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const restore = async (p: PackageSummary) => {
    setBusy(p.id);
    setError(null);
    try {
      await packagesApi.restore(owner, p.name);
      onChange();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };
  return (
    <>
      {error && (
        <p role="alert" className="mb-3 text-[13px] text-danger">
          Couldn&apos;t restore it: {error}
        </p>
      )}
      <ul className="border-t border-line">
        {rows.map((p) => (
          <li key={p.id} className="flex items-center gap-4 border-b border-line py-4">
            <span className="text-subtle">
              <KindIcon kind={p.kind} className="size-[18px]" />
            </span>
            <div className="min-w-0 flex-1">
              <p className="truncate text-[14px] font-medium">{p.name}</p>
              <p className="mt-0.5 text-[12.5px] text-muted">
                {p.deleted_at !== null && <>Deleted {agoMs(p.deleted_at, now)}</>}
                {p.purge_at !== null && <> · gone for good {until(p.purge_at, now)}</>} · {formatBytes(p.size_bytes)}
              </p>
            </div>
            <button type="button" onClick={() => void restore(p)} disabled={busy !== null} className={btn}>
              <Undo2 className="size-3.5" /> {busy === p.id ? <span className="shimmer">Restoring…</span> : "Restore"}
            </button>
          </li>
        ))}
      </ul>
    </>
  );
}

/** When something still to come happens: "in 5 days", "in 3 hours", "within the hour". */
export function until(ms: number, now: number): string {
  const h = Math.floor((ms - now) / 3_600_000);
  if (h < 1) return "within the hour";
  if (h < 48) return `in ${h} hour${h === 1 ? "" : "s"}`;
  return `in ${Math.round(h / 24)} days`;
}

/**
 * No packages yet. The owner's people get the three commands that push the first one, with the
 * registry's own host; everyone else is only told there's nothing.
 */
function FirstPush({ owner, member }: { owner: string; member: boolean }) {
  const [info, setInfo] = useState<PackagesInfo | null>(null);
  useEffect(() => {
    if (!member) return;
    let live = true;
    packagesApi.info().then(
      (i) => live && setInfo(i),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [member]);
  if (!member) return <Empty>No packages here yet.</Empty>;
  const host = info?.host ?? "roll.sh";
  const steps: [string, string][] = [
    ["Sign Docker in to roll's registry, with your roll login", "roll packages login"],
    ["Name an image after this owner", `docker tag my-app ${host}/${owner}/my-app:1.0.0`],
    ["Push it", `docker push ${host}/${owner}/my-app:1.0.0`],
  ];
  return (
    <div className="rounded-xl border border-line bg-panel p-6 sm:p-8">
      <h3 className="text-[17px] font-semibold tracking-[-0.03em]">Push the first package</h3>
      <p className="mt-1.5 max-w-[64ch] text-[13.5px] leading-relaxed text-muted">
        roll hosts container images, Helm charts and any other OCI artifact under <span className="font-mono text-fg">{host}/{owner}/</span>. A new package is private until
        someone makes it public or links it to a public repository.
      </p>
      <ol className="mt-6 space-y-4">
        {steps.map(([what, command], i) => (
          <li key={command} className="grid grid-cols-[1.5rem_minmax(0,1fr)] gap-x-3">
            <span className="mt-0.5 flex size-5 items-center justify-center rounded-full border border-line-2 font-mono text-[11px] text-muted">{i + 1}</span>
            <div className="min-w-0">
              <p className="text-[13px] text-muted">{what}</p>
              <div className="mt-1.5 max-w-[40rem]">
                <Command command={command} />
              </div>
            </div>
          </li>
        ))}
      </ol>
      <p className="mt-6 text-[12.5px] text-subtle">
        Helm and ORAS work the same way: <span className="font-mono">helm push chart.tgz oci://{host}/{owner}/charts</span>.
      </p>
    </div>
  );
}
