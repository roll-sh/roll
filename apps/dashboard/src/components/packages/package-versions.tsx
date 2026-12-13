import { ChevronRight, Download, ShieldCheck, Trash2, X } from "lucide-react";
import { useEffect, useState } from "react";
import { Collapse } from "@/components/agents/animated-height";
import { btn, Confirm, Connecting, ErrorNote, LoadError } from "@/components/ui";
import {
  artifactLabel,
  packagesApi,
  platformName,
  realPlatforms,
  shortDigest,
  type Descriptor,
  type Package,
  type Version,
  type VersionDetail,
} from "@/lib/packages-api";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { agoMs, formatDateTime } from "@/lib/time";
import { Command, DigestChip, ShowMore, TagChip, usePages } from "./shared";

type Show = "all" | "tagged" | "untagged";
const SHOWS: { value: Show; label: string }[] = [
  { value: "tagged", label: "Tagged" },
  { value: "untagged", label: "Untagged" },
  { value: "all", label: "All" },
];

/**
 * A package's versions, newest push first: each manifest someone pushed, the tags on it, what it
 * runs on, its size and its pulls. A row opens onto what it's made of (layers, an index's images,
 * signatures and SBOMs) and the command that pulls exactly it. Writers take a tag off; managers
 * delete a version.
 */
export function PackageVersions({ pkg, now }: { pkg: Package; now: number }) {
  const [show, setShow] = useState<Show>("tagged");
  const pages = usePages<Version>(`${pkg.id}|${show}`, (after) =>
    packagesApi.versions(pkg.owner, pkg.name, { tagged: show === "all" ? undefined : show === "tagged", limit: 30, after }),
  );
  const [open, setOpen] = useState<string | null>(null);
  return (
    <section>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div role="group" aria-label="Which versions" className="inline-flex rounded-lg border border-line p-0.5">
          {SHOWS.map((s) => (
            <button
              key={s.value}
              type="button"
              aria-pressed={show === s.value}
              onClick={() => {
                setShow(s.value);
                setOpen(null);
              }}
              className={`rounded-md px-3 py-1 text-[12.5px] outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-accent/70 ${
                show === s.value ? "bg-fg/[0.08] font-medium text-fg" : "text-muted hover:text-fg"
              }`}
            >
              {s.label}
            </button>
          ))}
        </div>
        {pkg.retention.untagged_days !== null && (
          <p className="text-[12.5px] text-subtle">
            Untagged versions are deleted after {pkg.retention.untagged_days} day{pkg.retention.untagged_days === 1 ? "" : "s"}.
          </p>
        )}
      </div>

      <div className="mt-4">
        {pages.error ? (
          <LoadError what="versions" error={pages.error} onRetry={pages.reload} className="rounded-xl border border-line px-5 py-4" />
        ) : !pages.rows ? (
          <Connecting shape="lines" rows={5} label="Loading versions…" />
        ) : pages.rows.length === 0 ? (
          <p className="rounded-xl border border-dashed border-line px-6 py-12 text-center text-[13px] text-subtle">
            {show === "untagged" ? "No untagged versions." : show === "tagged" ? "No tagged versions." : "Nothing pushed yet."}
          </p>
        ) : (
          <ul className="overflow-clip rounded-xl border border-line bg-panel">
            {pages.rows.map((v) => (
              <VersionRow key={v.digest} pkg={pkg} v={v} now={now} open={open === v.digest} onToggle={() => setOpen(open === v.digest ? null : v.digest)} onChange={pages.reload} />
            ))}
          </ul>
        )}
        <ShowMore pages={pages} what="versions" />
      </div>
    </section>
  );
}

function VersionRow({ pkg, v, now, open, onToggle, onChange }: { pkg: Package; v: Version; now: number; open: boolean; onToggle: () => void; onChange: () => void }) {
  const platforms = realPlatforms(v.platforms);
  const signed = v.referrers.some((r) => artifactLabel(r.artifact_type) === "Signature");
  return (
    <li className="border-b border-line last:border-b-0">
      <div className={`flex items-center gap-3 px-4 py-3 transition-colors duration-150 ${open ? "bg-fg/[0.03]" : "hover:bg-fg/[0.03]"}`}>
        <button
          type="button"
          onClick={onToggle}
          aria-expanded={open}
          aria-label={`${open ? "Hide" : "Show"} what ${v.tags[0] ?? shortDigest(v.digest)} is made of`}
          className="flex size-6 shrink-0 items-center justify-center rounded-md text-subtle outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70"
        >
          <ChevronRight className={`size-4 transition-transform duration-200 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
        </button>
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-5 gap-y-1.5">
          <div className="flex min-w-0 flex-wrap items-center gap-1.5 sm:min-w-[12rem]">
            {v.tags.length === 0 ? (
              <span className="text-[12.5px] text-subtle">untagged</span>
            ) : (
              v.tags.slice(0, 3).map((t) => <TagChip key={t} tag={t} latest={t === pkg.latest?.tag} />)
            )}
            {v.tags.length > 3 && <span className="text-[12px] text-subtle">+{v.tags.length - 3}</span>}
            {signed && (
              <span className="flex items-center gap-1 text-[12px] text-ok" title="Signed">
                <ShieldCheck className="size-3.5" />
              </span>
            )}
          </div>
          <DigestChip digest={v.digest} />
          <p className="ml-auto flex flex-wrap items-center gap-x-4 gap-y-1 text-[12.5px] text-muted">
            {platforms.length === 0 && <span className="max-md:hidden md:w-28" />}
            {platforms.length > 0 && (
              <span className="font-mono text-[11.5px] max-md:hidden md:w-28 md:text-right" title={platforms.map(platformName).join(", ")}>
                {platforms.length === 1 ? platformName(platforms[0]) : `${platforms.length} platforms`}
              </span>
            )}
            <span className="font-mono tabular-nums sm:w-[4.5rem] sm:text-right">{formatBytes(v.size_bytes)}</span>
            <span className="flex items-center justify-end gap-1 max-sm:hidden sm:w-[4.5rem]" title={`${v.pulls.toLocaleString("en-US")} pulls`}>
              {v.pulls > 0 && (
                <>
                  <Download className="size-3.5" />
                  <span className="font-mono tabular-nums">{formatCount(v.pulls)}</span>
                </>
              )}
            </span>
            <span className="sm:w-40 sm:text-right" title={formatDateTime(v.pushed_at / 1000)}>
              {agoMs(v.pushed_at, now)} <span className="max-sm:hidden">by {v.pushed_by.name}</span>
            </span>
          </p>
        </div>
      </div>
      <Collapse open={open}>
        <Detail pkg={pkg} v={v} onChange={onChange} />
      </Collapse>
    </li>
  );
}

const th = "pb-1.5 text-left text-[11px] font-medium tracking-[0.04em] text-subtle uppercase";

/** What a version is made of, read when its row opens. */
function Detail({ pkg, v, onChange }: { pkg: Package; v: Version; onChange: () => void }) {
  const [detail, setDetail] = useState<VersionDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [turn, setTurn] = useState(0);
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    setError(null);
    packagesApi.version(pkg.owner, pkg.name, v.digest).then(
      (d) => live && setDetail(d),
      (e: unknown) => live && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      live = false;
    };
  }, [pkg.owner, pkg.name, v.digest, turn]);

  const act = async (key: string, what: () => Promise<unknown>) => {
    setBusy(key);
    setFailed(null);
    try {
      await what();
      onChange();
    } catch (e) {
      setFailed(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="border-t border-line bg-bg/40 px-4 py-5 sm:pr-6 sm:pl-[3.25rem]">
      {error ? (
        <LoadError what="this version" error={error} onRetry={() => setTurn((t) => t + 1)} className="" />
      ) : !detail ? (
        <Connecting shape="lines" rows={3} label="Loading the version…" />
      ) : (
        <div className="space-y-6">
          <div className="max-w-[46rem]">
            <p className="mb-1.5 text-[12px] text-muted">Pull exactly this version, whatever its tags point at later</p>
            <Command command={detail.pull_command} label="Copy the command that pulls this digest" />
          </div>

          {v.tags.length > 0 && (
            <div>
              <h3 className={th}>Tags</h3>
              <ul className="flex flex-wrap gap-1.5">
                {v.tags.map((t) => (
                  <li key={t} className="flex items-center gap-0.5">
                    <TagChip tag={t} latest={t === pkg.latest?.tag} />
                    {pkg.viewer.can_write && (
                      <button
                        type="button"
                        disabled={busy !== null}
                        onClick={() => void act(`tag:${t}`, () => packagesApi.untag(pkg.owner, pkg.name, t))}
                        aria-label={`Take the tag ${t} off this version`}
                        title="Take the tag off (the version stays)"
                        className="flex size-5 items-center justify-center rounded text-subtle outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-40"
                      >
                        <X className="size-3.5" />
                      </button>
                    )}
                  </li>
                ))}
              </ul>
            </div>
          )}

          {detail.manifests.length > 0 && <Descriptors title="Images in this index" rows={detail.manifests} first="Platform" name={(d) => (d.platform ? platformName(d.platform) : artifactLabel(d.artifact_type))} />}
          {detail.layers.length > 0 && <Descriptors title={`Layers (${detail.layers.length})`} rows={detail.layers} first="Type" name={(d) => layerType(d.media_type)} />}
          {detail.referrers_list.length > 0 && <Descriptors title="Signatures, SBOMs and attestations" rows={detail.referrers_list} first="What" name={(d) => artifactLabel(d.artifact_type)} />}

          {Object.keys(detail.annotations).length > 0 && (
            <div>
              <h3 className={th}>Labels</h3>
              <dl className="grid gap-x-6 gap-y-1 text-[12.5px] sm:grid-cols-[max-content_minmax(0,1fr)]">
                {Object.entries(detail.annotations).map(([k, val]) => (
                  <div key={k} className="contents">
                    <dt className="font-mono text-muted">{k.replace("org.opencontainers.image.", "")}</dt>
                    <dd className="min-w-0 font-mono break-words">{val}</dd>
                  </div>
                ))}
              </dl>
            </div>
          )}

          <p className="text-[12px] text-subtle">
            <span className="font-mono">{detail.media_type}</span>
            {detail.last_pulled_at !== null && <> · last pulled {formatDateTime(detail.last_pulled_at / 1000)}</>}
          </p>

          {pkg.viewer.can_manage &&
            (asking ? (
              <div className="max-w-[34rem]">
                <Confirm
                  word={shortDigest(v.digest)}
                  action="Delete this version"
                  busy={busy === "delete"}
                  onConfirm={() => void act("delete", () => packagesApi.deleteVersion(pkg.owner, pkg.name, v.digest))}
                  onCancel={() => setAsking(false)}
                >
                  This deletes the version{v.tags.length > 0 && <> and its tag{v.tags.length === 1 ? "" : "s"}</>}. Anything that pulls it, by tag or by digest, stops working, and it can&apos;t be
                  restored.
                </Confirm>
              </div>
            ) : (
              <button type="button" onClick={() => setAsking(true)} className={`${btn} hover:border-danger/50 hover:text-danger`}>
                <Trash2 className="size-3.5" /> Delete this version
              </button>
            ))}
          <ErrorNote error={failed} />
        </div>
      )}
    </div>
  );
}

/** A layer's media type as people read it: `tar+gzip`, `tar+zstd`, a chart, a config. */
function layerType(media: string): string {
  const m = media.match(/\.([a-z0-9.+-]+)$/i)?.[1] ?? media;
  return m.replace(/^(image\.)?(rootfs\.diff|layer\.v1)\./, "").replace(/^v1\./, "");
}

function Descriptors({ title, rows, first, name }: { title: string; rows: Descriptor[]; first: string; name: (d: Descriptor) => string }) {
  return (
    <div className="min-w-0">
      <h3 className={th}>{title}</h3>
      <div className="overflow-x-auto scroll-fade-x">
        <table className="w-full max-w-[46rem] min-w-[26rem] table-fixed text-[12.5px]">
          <colgroup>
            <col className="w-[44%]" />
            <col />
            <col className="w-24" />
          </colgroup>
          <thead className="sr-only">
            <tr>
              <th>{first}</th>
              <th>Digest</th>
              <th>Size</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((d, i) => (
              <tr key={`${d.digest}:${i}`} className="border-t border-line first:border-t-0">
                <td title={name(d)} className="truncate py-1.5 pr-4 font-mono text-muted">
                  {name(d)}
                </td>
                <td className="py-1.5 pr-4">
                  <DigestChip digest={d.digest} />
                </td>
                <td className="py-1.5 text-right font-mono whitespace-nowrap tabular-nums">{formatBytes(d.size)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
