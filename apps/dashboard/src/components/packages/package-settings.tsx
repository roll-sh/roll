import { useNavigate, useRouter } from "@tanstack/react-router";
import { useState, type ReactNode } from "react";
import { Confirm, danger, ErrorNote, input, primary, Switch } from "@/components/ui";
import { isPackagesError, packagesApi, packagesQuery, type Package, type PackagePatch } from "@/lib/packages-api";

type Reads = "private" | "public" | "repo";

const READS: { value: Reads; label: string; what: string }[] = [
  { value: "private", label: "Private", what: "Only the owner's people, and tokens they make, can pull it." },
  { value: "public", label: "Public", what: "Anyone can pull it, without signing in." },
  { value: "repo", label: "Follow the repository", what: "Whoever reads the linked repository can pull it: public while the repository is." },
];

/** What a refusal means here, in the page's words. */
function reason(e: unknown): string {
  if (isPackagesError(e, "repo_not_owned")) return "That repository belongs to another owner. A package links only to its own owner's repositories.";
  if (isPackagesError(e, "not_linked")) return "Link a repository first: there's nothing to follow yet.";
  if (isPackagesError(e, "in_trash")) return "This package is in the trash. Restore it first.";
  return e instanceof Error ? e.message : String(e);
}

/**
 * A package's settings, for its managers: who can pull it, the repository it's built from, its
 * description, how long untagged versions are kept, and deleting it. Each block saves by itself.
 */
export function PackageSettings({ pkg }: { pkg: Package }) {
  const router = useRouter();
  const navigate = useNavigate();
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<{ at: string; text: string } | null>(null);
  const [repo, setRepo] = useState(pkg.repo?.full_name ?? "");
  const [description, setDescription] = useState(pkg.description_set ?? "");
  const [keep, setKeep] = useState(pkg.retention.untagged_days !== null);
  const [days, setDays] = useState(String(pkg.retention.untagged_days ?? 14));
  const [deleting, setDeleting] = useState(false);

  const run = async (at: string, what: () => Promise<unknown>, then?: () => void) => {
    setBusy(at);
    setError(null);
    try {
      await what();
      if (then) then();
      else await router.invalidate();
    } catch (e) {
      setError({ at, text: reason(e) });
    } finally {
      setBusy(null);
    }
  };
  const patch = (at: string, p: PackagePatch) => run(at, () => packagesApi.update(pkg.owner, pkg.name, p));
  const err = (at: string) => <ErrorNote error={error?.at === at ? error.text : null} />;

  const reads: Reads = pkg.follows_repo ? "repo" : pkg.visibility_set;
  const linked = pkg.repo?.full_name ?? "";
  const daysN = Number(days);
  const daysOk = Number.isInteger(daysN) && daysN >= 1 && daysN <= 3650;
  const retentionDirty = keep !== (pkg.retention.untagged_days !== null) || (keep && daysN !== pkg.retention.untagged_days);

  return (
    <div className="max-w-[46rem] space-y-6">
      <Block title="Who can pull it" note={pkg.follows_repo && pkg.repo ? `Now ${pkg.visibility}, like ${pkg.repo.full_name}.` : undefined}>
        <div role="radiogroup" aria-label="Who can pull it" className="space-y-1.5">
          {READS.map((r) => {
            const off = r.value === "repo" && !pkg.repo;
            const on = reads === r.value;
            return (
              <button
                key={r.value}
                type="button"
                role="radio"
                aria-checked={on}
                disabled={off || busy !== null}
                onClick={() => !on && void patch("reads", r.value === "repo" ? { follows_repo: true } : { follows_repo: false, visibility: r.value })}
                className={`flex w-full items-start gap-3 rounded-lg border px-3.5 py-3 text-left outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-50 ${
                  on ? "border-accent/60 bg-accent/[0.06]" : "border-line hover:border-line-2"
                }`}
              >
                <span aria-hidden className={`mt-1 flex size-3.5 shrink-0 items-center justify-center rounded-full border ${on ? "border-accent" : "border-line-2"}`}>
                  {on && <span className="size-1.5 rounded-full bg-accent" />}
                </span>
                <span className="min-w-0">
                  <span className="block text-[13.5px] font-medium">{r.label}</span>
                  <span className="mt-0.5 block text-[12.5px] leading-relaxed text-muted">{off ? "Link a repository below to follow it." : r.what}</span>
                </span>
              </button>
            );
          })}
        </div>
        {err("reads")}
      </Block>

      <Block title="Repository" note="The repository this package is built from. Its page lists the package, and the package can follow who reads it.">
        <form
          className="flex flex-wrap items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            void patch("repo", { repo: repo.trim() || null });
          }}
        >
          <label className="min-w-0 flex-1">
            <span className="sr-only">Repository</span>
            <input value={repo} onChange={(e) => setRepo(e.target.value)} placeholder={`${pkg.owner}/repository`} spellCheck={false} className={`${input} w-full font-mono text-[12.5px]`} />
          </label>
          <button type="submit" disabled={busy !== null || repo.trim() === linked} className={primary}>
            {busy === "repo" ? <span className="shimmer">Saving…</span> : repo.trim() ? "Link" : "Unlink"}
          </button>
        </form>
        {linked && !repo.trim() && <p className="mt-2 text-[12.5px] text-muted">Unlinking makes the package private.</p>}
        {err("repo")}
      </Block>

      <Block title="Description" note="Left empty, it's the description the newest tagged version was built with.">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void patch("description", { description: description.trim() || null });
          }}
        >
          <label>
            <span className="sr-only">Description</span>
            <textarea value={description} onChange={(e) => setDescription(e.target.value)} maxLength={4000} rows={3} className={`${input} block w-full resize-y leading-relaxed`} />
          </label>
          <div className="mt-2 flex justify-end">
            <button type="submit" disabled={busy !== null || description.trim() === (pkg.description_set ?? "")} className={primary}>
              {busy === "description" ? <span className="shimmer">Saving…</span> : "Save"}
            </button>
          </div>
        </form>
        {err("description")}
      </Block>

      <Block title="Untagged versions" note="Every push of a tag that already exists leaves the old version behind without one. Tagged versions are never deleted for you.">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void run("retention", () => packagesApi.setRetention(pkg.owner, pkg.name, keep ? daysN : null));
          }}
        >
          <label className="flex items-start gap-3 text-[13.5px]">
            <Switch checked={keep} onChange={setKeep} aria-label="Delete old untagged versions" />
            <span className="flex flex-wrap items-center gap-2">
              Delete untagged versions older than
              <input
                value={days}
                onChange={(e) => setDays(e.target.value)}
                disabled={!keep}
                inputMode="numeric"
                aria-label="Days"
                className={`${input} w-16 py-1 text-center font-mono text-[12.5px] disabled:opacity-50`}
              />
              days
            </span>
          </label>
          {keep && !daysOk && <p className="mt-2 text-[12.5px] text-danger">From 1 to 3650 days.</p>}
          <div className="mt-3 flex justify-end">
            <button type="submit" disabled={busy !== null || !retentionDirty || (keep && !daysOk)} className={primary}>
              {busy === "retention" ? <span className="shimmer">Saving…</span> : "Save"}
            </button>
          </div>
        </form>
        {err("retention")}
      </Block>

      <section className="rounded-xl border border-danger/30 p-5">
        <h2 className="text-[14px] font-semibold tracking-[-0.01em]">Delete this package</h2>
        <p className="mt-1 text-[13px] leading-relaxed text-muted">It goes to the trash, where the owner&apos;s managers can restore it for a few days. Pulls stop working at once.</p>
        <div className="mt-4">
          {deleting ? (
            <Confirm
              word={pkg.name}
              action="Delete the package"
              busy={busy === "delete"}
              onConfirm={() =>
                void run(
                  "delete",
                  () => packagesApi.remove(pkg.owner, pkg.name),
                  () => void navigate({ href: `/${pkg.owner}${packagesQuery({ q: "", kind: "", sort: "updated", trash: true })}` }),
                )
              }
              onCancel={() => setDeleting(false)}
            >
              Every version and tag of <span className="font-mono text-fg">{pkg.full_name}</span> goes with it.
            </Confirm>
          ) : (
            <button type="button" onClick={() => setDeleting(true)} className={danger}>
              Delete the package
            </button>
          )}
        </div>
        {err("delete")}
      </section>
      <p className="text-[12px] text-subtle">
        The same from a terminal: <span className="font-mono">roll packages visibility</span>, <span className="font-mono">link</span>, <span className="font-mono">retention</span> and{" "}
        <span className="font-mono">delete</span>.
      </p>
    </div>
  );
}

function Block({ title, note, children }: { title: string; note?: string; children: ReactNode }) {
  return (
    <section className="rounded-xl border border-line bg-panel p-5">
      <h2 className="text-[14px] font-semibold tracking-[-0.01em]">{title}</h2>
      {note && <p className="mt-1 text-[13px] leading-relaxed text-muted">{note}</p>}
      <div className="mt-4">{children}</div>
    </section>
  );
}
