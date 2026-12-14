import { FileArchive, Package, Pencil, Tag, Upload, X } from "lucide-react";
import { useRef, useState } from "react";
import { DownloadLink } from "@/components/code/download-link";
import { Markdown } from "@/components/code/markdown";
import { Link } from "@/components/link";
import { compareHref, releaseHref, treeHref } from "@/components/repo/paths";
import { btn, Confirm, CopyButton, ErrorNote, input, primary, useCopy } from "@/components/ui";
import type { NewRelease, Release } from "@/lib/code-api";
import { releasesApi } from "@/lib/releases-api";
import { forgetDrafts, useDraft, useLeaveGuard } from "@/lib/drafts";
import { formatBytes, ROLL_API } from "@/lib/roll-api";
import { ago } from "@/lib/time";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A release file's largest (the server's `MAX_ASSET`, GitHub's 2 GiB). */
const MAX_FILE = 2 * 1024 ** 3;

/** A release's source archives (`…/archive/{tag}.zip`): each part of a tag encoded (it may hold `/`). */
const archive = (repo: string, tag: string, ext: "zip" | "tar.gz") => `${ROLL_API}/v1/code/repos/${repo}/archive/${tag.split("/").map(encodeURIComponent).join("/")}.${ext}`;

function Badge({ children, strong = false }: { children: string; strong?: boolean }) {
  return <span className={`shrink-0 rounded-full border border-line-2 px-2 py-px text-[11px] ${strong ? "text-fg" : "text-muted"}`}>{children}</span>;
}

/**
 * One release (GitHub's): its title, what it is (latest, a prerelease, a draft), who published
 * it when, its notes and its source archives. Its writers edit, publish or delete it here.
 */
export function ReleaseCard({
  repo,
  open,
  release: r,
  now,
  writer,
  linked,
  since = null,
  onChanged,
}: {
  repo: string;
  /** The repo is public: its downloads are plain links (`DownloadLink`). */
  open: boolean;
  release: Release;
  now: number;
  writer: boolean;
  linked: boolean;
  /** The release before it: a link to what changed since (GitHub's "changes since"). */
  since?: string | null;
  onChanged: (r: Release | null) => void;
}) {
  const [mode, setMode] = useState<"view" | "edit" | "delete">("view");
  // A file asked about before it goes (GitHub's): its id while the question is open.
  const [dropping, setDropping] = useState<string | null>(null);
  const { copied, copy } = useCopy();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The file going up (which of how many, and how far), and what stops it.
  const [sending, setSending] = useState<{ name: string; at: number; of: number; loaded: number; total: number } | null>(null);
  const stop = useRef<AbortController | null>(null);
  // Closing the tab asks first; moving to another page lets it finish (it shows when you're back).
  useLeaveGuard(sending !== null);
  // Each file goes up in turn; one refused doesn't stop the rest, and the error names each one
  // that failed. Cancel stops the file going up and those after it.
  // Files chosen with names the release has: asked about before anything goes up.
  const [clash, setClash] = useState<{ files: File[]; names: string[] } | null>(null);
  // A file being renamed: its id and the name typed so far.
  const [renaming, setRenaming] = useState<{ id: string; name: string } | null>(null);
  const choose = (files: File[]) => {
    const names = files.map((f) => f.name).filter((n) => r.assets.some((a) => a.name === n));
    if (names.length) setClash({ files, names });
    else void upload(files);
  };
  /** One file in place of the release's of its name: the old one stays downloadable while it goes
   *  up, and the server swaps them in one write once it's in (nothing in between, nothing left). */
  const replace = (f: File, old: string, signal: AbortSignal, onProgress: (loaded: number, total: number) => void) =>
    releasesApi.uploadAsset(repo, r.id, f, { signal, onProgress, replaces: old });
  const upload = async (files: File[], replacing = false) => {
    const ctl = new AbortController();
    stop.current = ctl;
    setError(null);
    let sent = 0;
    const failed: string[] = [];
    for (const [i, f] of files.entries()) {
      if (ctl.signal.aborted) break;
      if (f.size > MAX_FILE) {
        failed.push(`${f.name}: over a release file's ${formatBytes(MAX_FILE)}`);
        continue;
      }
      setSending({ name: f.name, at: i + 1, of: files.length, loaded: 0, total: f.size });
      const onProgress = (loaded: number, total: number) => setSending((s) => s && { ...s, loaded, total });
      const old = replacing ? r.assets.find((a) => a.name === f.name) : undefined;
      try {
        if (old) await replace(f, old.id, ctl.signal, onProgress);
        else await releasesApi.uploadAsset(repo, r.id, f, { signal: ctl.signal, onProgress });
        sent++;
      } catch (e) {
        if (!ctl.signal.aborted) failed.push(`${f.name}: ${message(e)}`);
      }
    }
    stop.current = null;
    setSending(null);
    if (failed.length) setError(failed.join(" · "));
    if (sent) onChanged(r);
  };
  const act = async (f: () => Promise<Release | null>) => {
    setBusy(true);
    setError(null);
    try {
      onChanged(await f());
      setMode("view");
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };
  if (mode === "edit") return <ReleaseForm repo={repo} release={r} onCancel={() => setMode("view")} onSaved={(x) => (setMode("view"), onChanged(x))} />;
  const when = r.published_at ?? r.created_at;
  return (
    <article className="rounded-xl border border-line bg-panel">
      <header className="flex flex-wrap items-center gap-x-2.5 gap-y-1.5 border-b border-line px-5 py-4">
        <h2 className="min-w-0 text-[20px] font-semibold tracking-[-0.04em]">
          {linked ? (
            <Link href={releaseHref(repo, r.tag)} className="hover:underline">
              {r.name}
            </Link>
          ) : (
            r.name
          )}
        </h2>
        {r.latest && <Badge strong>Latest</Badge>}
        {r.prerelease && <Badge>Pre-release</Badge>}
        {r.draft && <Badge>Draft</Badge>}
        {writer && (
          <span className="ml-auto flex gap-2">
            {r.draft && (
              <button type="button" className={btn} disabled={busy} onClick={() => void act(() => releasesApi.update(repo, r.id, { draft: false }))}>
                Publish
              </button>
            )}
            {/* Not while files go up: the form would hide their progress, and deleting would drop them. */}
            <button type="button" className={btn} disabled={busy || sending !== null} onClick={() => setMode("edit")}>
              Edit
            </button>
            <button type="button" className={btn} disabled={busy || sending !== null} onClick={() => setMode("delete")}>
              Delete
            </button>
          </span>
        )}
        <p className="flex basis-full flex-wrap items-center gap-x-2 text-[13px] text-muted">
          <Link href={treeHref(repo, r.tag)} className="inline-flex items-center gap-1 font-mono text-[12px] hover:text-fg">
            <Tag className="size-3.5" strokeWidth={1.5} /> {r.tag}
          </Link>
          {r.changeset === null && <span className="text-subtle">{r.draft ? "(tagged when published)" : "(the tag is gone)"}</span>}
          <span>
            {r.author ? (
              <>
                <Link href={`/${r.author.name}`} className="font-medium text-fg/85 hover:underline">
                  {r.author.display_name || r.author.name}
                </Link>{" "}
                {r.draft ? "drafted it" : "released it"}
              </>
            ) : r.draft ? (
              "drafted"
            ) : (
              "released"
            )}{" "}
            {ago(when, now)}
          </span>
          {since && !r.draft && r.changeset && (
            <Link href={compareHref(repo, since, r.tag)} rel="nofollow" className="text-[12.5px] hover:text-fg">
              Changes since {since}
            </Link>
          )}
        </p>
      </header>
      {mode === "delete" && (
        <div className="px-5 pt-4">
          <Confirm word={r.tag} action="Delete release" busy={busy} onConfirm={() => void act(async () => (await releasesApi.remove(repo, r.id), null))} onCancel={() => setMode("view")}>
            Delete the release {r.name} and its uploaded files? Its tag stays, with the code at it.
          </Confirm>
        </div>
      )}
      <div className="px-5 py-4">
        {r.body.trim() ? <Markdown source={r.body} repo={repo} className="text-[14px]" /> : <p className="text-[13px] text-subtle">No notes.</p>}
        <ErrorNote error={error} />
      </div>
      {(r.changeset !== null || r.assets.length > 0 || writer) && (
        <footer className="border-t border-line px-5 py-3">
          <h3 className="text-[12px] font-medium text-muted">Assets</h3>
          {r.assets.length > 0 && (
            <ul className="mt-1.5 divide-y divide-line text-[13px]">
              {r.assets.map((a) => (
                <li key={a.id} className="flex items-center gap-3 py-1.5">
                  {renaming?.id === a.id ? (
                    <form
                      className="flex min-w-0 flex-1 items-center gap-1.5"
                      onSubmit={(e) => {
                        e.preventDefault();
                        const to = renaming.name.trim();
                        if (!to || to === a.name) return setRenaming(null);
                        void act(async () => (await releasesApi.renameAsset(repo, r.id, a.id, to), setRenaming(null), r));
                      }}
                    >
                      <input
                        aria-label={`New name for ${a.name}`}
                        className={`${input} h-7 min-w-0 flex-1 font-mono text-[12.5px]`}
                        value={renaming.name}
                        onChange={(e) => setRenaming({ id: a.id, name: e.target.value })}
                        onKeyDown={(e) => e.key === "Escape" && setRenaming(null)}
                        maxLength={255}
                        autoFocus
                        spellCheck={false}
                      />
                      <button type="submit" disabled={busy} className="inline-flex h-6 items-center rounded-md px-2 text-[12px] text-fg hover:bg-fg/[0.06]">
                        Rename
                      </button>
                      <button type="button" onClick={() => setRenaming(null)} className="inline-flex h-6 items-center rounded-md px-2 text-[12px] text-muted hover:text-fg">
                        Cancel
                      </button>
                    </form>
                  ) : (
                    <DownloadLink href={releasesApi.fileUrl(repo, r.tag, a.name)} open={open} className="inline-flex min-w-0 items-center gap-1.5 text-accent hover:underline">
                      <Package className="size-3.5 shrink-0" strokeWidth={1.5} /> <span className="truncate">{a.name}</span>
                    </DownloadLink>
                  )}
                  <span className="ml-auto shrink-0 font-mono text-[11.5px] text-subtle tabular-nums">
                    {formatBytes(a.size)} · {a.downloads} {a.downloads === 1 ? "download" : "downloads"}
                  </span>
                  {a.digest && <CopyButton id={a.id} text={a.digest} copied={copied} onCopy={copy} label={`Copy SHA-256 of ${a.name}: ${a.digest.slice(7, 19)}…`} />}
                  {writer && renaming?.id !== a.id && (
                    <button type="button" aria-label={`Rename ${a.name}`} title="Rename" disabled={busy} onClick={() => setRenaming({ id: a.id, name: a.name })} className="grid size-6 shrink-0 place-items-center rounded-md text-subtle hover:bg-fg/[0.06] hover:text-fg">
                      <Pencil className="size-3.5" strokeWidth={1.5} />
                    </button>
                  )}
                  {writer &&
                    (dropping === a.id ? (
                      <span className="flex shrink-0 items-center gap-1.5 text-[12px]">
                        <span className="text-muted">Delete it?</span>
                        <button
                          type="button"
                          disabled={busy}
                          onClick={() => void act(async () => (await releasesApi.removeAsset(repo, r.id, a.id), setDropping(null), r))}
                          className="inline-flex h-6 items-center rounded-md px-2 text-danger hover:bg-danger/10"
                        >
                          Delete
                        </button>
                        <button type="button" onClick={() => setDropping(null)} className="inline-flex h-6 items-center rounded-md px-2 text-muted hover:text-fg">
                          Keep
                        </button>
                      </span>
                    ) : (
                      <button type="button" aria-label={`Delete ${a.name}`} title="Delete" disabled={busy} onClick={() => setDropping(a.id)} className="grid size-6 shrink-0 place-items-center rounded-md text-subtle hover:bg-fg/[0.06] hover:text-fg">
                        <X className="size-3.5" strokeWidth={1.5} />
                      </button>
                    ))}
                </li>
              ))}
            </ul>
          )}
          {r.changeset !== null && (
            <ul className="mt-1.5 flex flex-wrap gap-x-5 gap-y-1 text-[13px]">
              {(["zip", "tar.gz"] as const).map((ext) => (
                <li key={ext}>
                  <DownloadLink href={archive(repo, r.tag, ext)} open={open} className="inline-flex items-center gap-1.5 text-accent hover:underline">
                    <FileArchive className="size-3.5" strokeWidth={1.5} /> Source code ({ext})
                  </DownloadLink>
                </li>
              ))}
            </ul>
          )}
          {writer && sending && <UploadProgress {...sending} onCancel={() => stop.current?.abort()} />}
          {writer && clash && !sending && (
            <div role="alert" className="mt-2.5 flex flex-wrap items-center gap-2 text-[12.5px]">
              <span className="text-muted">
                {clash.names.length === 1 ? `${clash.names[0]} is` : `${clash.names.join(", ")} are`} on this release already.
              </span>
              <button type="button" onClick={() => (setClash(null), void upload(clash.files, true))} className="inline-flex h-6 items-center rounded-md px-2 text-fg hover:bg-fg/[0.06]">
                Replace {clash.names.length === 1 ? "it" : "them"}
              </button>
              {clash.files.length > clash.names.length && (
                <button type="button" onClick={() => (setClash(null), void upload(clash.files.filter((f) => !clash.names.includes(f.name))))} className="inline-flex h-6 items-center rounded-md px-2 text-muted hover:text-fg">
                  Skip {clash.names.length === 1 ? "it" : "them"}
                </button>
              )}
              <button type="button" onClick={() => setClash(null)} className="inline-flex h-6 items-center rounded-md px-2 text-muted hover:text-fg">
                Cancel
              </button>
            </div>
          )}
          {writer && !sending && !clash && (
            <label className={`${btn} mt-2.5 cursor-pointer ${busy ? "pointer-events-none opacity-40" : ""}`}>
              <Upload className="size-3.5" strokeWidth={1.5} /> Upload files
              <input
                type="file"
                multiple
                className="sr-only"
                onChange={(e) => {
                  const files = [...(e.target.files ?? [])];
                  e.target.value = "";
                  if (files.length) choose(files);
                }}
              />
            </label>
          )}
        </footer>
      )}
    </article>
  );
}

/** A release file going up: its name (which of how many), a bar, how far, and Cancel (the files
 *  already up stay). */
function UploadProgress({ name, at, of, loaded, total, onCancel }: { name: string; at: number; of: number; loaded: number; total: number; onCancel: () => void }) {
  const pct = total > 0 ? Math.min(100, Math.round((loaded / total) * 100)) : 0;
  return (
    <div className="mt-2.5 flex items-center gap-3 text-[12.5px]">
      <span className="min-w-0 truncate">
        {of > 1 && <span className="text-muted">{at} of {of} · </span>}
        {name}
      </span>
      <span role="progressbar" aria-label={`Uploading ${name}`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct} className="relative h-1 w-24 shrink-0 overflow-hidden rounded-full bg-line-2">
        <span className="absolute inset-y-0 left-0 rounded-full bg-accent motion-safe:transition-[width] motion-safe:duration-200 motion-safe:ease-out" style={{ width: `${pct}%` }} />
      </span>
      <span className="shrink-0 font-mono text-[11.5px] text-subtle tabular-nums">
        {formatBytes(loaded)} of {formatBytes(total)}
      </span>
      <button type="button" onClick={onCancel} className="ml-auto inline-flex h-6 shrink-0 items-center rounded-md px-2 text-muted hover:bg-fg/[0.06] hover:text-fg">
        Cancel
      </button>
    </div>
  );
}

/**
 * A release made or changed: its tag (made at a branch when new), title, notes with a preview,
 * and whether it's a prerelease; published, or saved as a draft. A new one's text is kept with
 * the repo for the tab's life, as a comment's is.
 */
export function ReleaseForm({
  repo,
  release,
  initialTag = "",
  branches = [],
  tags = [],
  defaultBranch = "",
  onCancel,
  onSaved,
}: {
  repo: string;
  release?: Release;
  initialTag?: string;
  /** Where a new tag can be made. */
  branches?: string[];
  /** The tags there are: offered as you type one (a release of one keeps it where it is). */
  tags?: string[];
  defaultBranch?: string;
  onCancel: () => void;
  onSaved: (r: Release) => void;
}) {
  const fresh = { tag: initialTag, target: defaultBranch, name: "", body: "", prerelease: false };
  const key = `release:${repo}:${release?.id ?? "new"}`;
  const [draft, setDraft] = useDraft(key, () => (release ? { tag: release.tag, target: "", name: release.name === release.tag ? "" : release.name, body: release.body, prerelease: release.prerelease } : fresh));
  const [preview, setPreview] = useState(false);
  const [busy, setBusy] = useState(false);
  const [generating, setGenerating] = useState(false);
  // Where a new tag is made; a tag there is already stays where it is, so none is sent for it.
  const target = tags.includes(draft.tag.trim()) ? undefined : draft.target || undefined;
  const [error, setError] = useState<string | null>(null);
  // GitHub's Generate release notes: what landed since the previous release, after what's written.
  const generate = async () => {
    setGenerating(true);
    setError(null);
    try {
      const n = await releasesApi.notes(repo, { tag: draft.tag.trim(), target: release ? undefined : target });
      setDraft((d) => ({ ...d, body: d.body.trim() ? `${d.body.trimEnd()}\n\n${n.body}` : n.body }));
      setPreview(false);
    } catch (e) {
      setError(message(e));
    } finally {
      setGenerating(false);
    }
  };
  const dirty = release
    ? draft.body !== release.body || draft.name !== (release.name === release.tag ? "" : release.name) || draft.prerelease !== release.prerelease
    : !!(draft.tag.trim() || draft.name.trim() || draft.body.trim());
  // Saved or given up, an edit's text goes: the next Edit starts from the release as it is then.
  const done = () => forgetDrafts(key);
  useLeaveGuard(dirty && !busy);
  const set = (patch: Partial<typeof draft>) => setDraft((d) => ({ ...d, ...patch }));
  const save = async (asDraft: boolean) => {
    setBusy(true);
    setError(null);
    try {
      const r = release
        ? await releasesApi.update(repo, release.id, { name: draft.name.trim(), body: draft.body, prerelease: draft.prerelease })
        : await releasesApi.create(repo, { tag: draft.tag.trim(), target, name: draft.name.trim(), body: draft.body, prerelease: draft.prerelease, draft: asDraft } satisfies NewRelease);
      // Published or saved: a new release's form starts empty next time.
      done();
      onSaved(r);
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };
  const ready = !busy && (!!release || draft.tag.trim().length > 0);
  return (
    <form
      className="space-y-4 rounded-xl border border-line bg-panel p-5"
      onSubmit={(e) => {
        e.preventDefault();
        void save(false);
      }}
    >
      <div className="flex flex-wrap gap-3">
        <label className="flex min-w-48 flex-1 flex-col gap-1 text-[12px] text-muted">
          Tag
          <input
            className={`${input} font-mono`}
            value={draft.tag}
            onChange={(e) => set({ tag: e.target.value })}
            placeholder="v1.0.0"
            list={!release && tags.length ? `release-tags-${repo}` : undefined}
            disabled={!!release}
            required
            autoFocus={!release && !initialTag}
            spellCheck={false}
          />
        </label>
        {!release && tags.length > 0 && (
          <datalist id={`release-tags-${repo}`}>
            {tags.map((t) => (
              <option key={t} value={t} />
            ))}
          </datalist>
        )}
        {!release && branches.length > 0 && !tags.includes(draft.tag.trim()) && (
          <label className="flex min-w-40 flex-col gap-1 text-[12px] text-muted">
            Made at, when new
            <select className={input} value={draft.target} onChange={(e) => set({ target: e.target.value })}>
              {branches.map((b) => (
                <option key={b} value={b}>
                  {b}
                </option>
              ))}
            </select>
          </label>
        )}
      </div>
      <label className="flex flex-col gap-1 text-[12px] text-muted">
        Title
        <input className={input} value={draft.name} onChange={(e) => set({ name: e.target.value })} placeholder={draft.tag.trim() || "The tag, when empty"} maxLength={200} />
      </label>
      <div className="rounded-lg border border-line focus-within:border-line-2">
        <div className="flex items-center border-b border-line px-2 pt-1.5">
          <div className="flex items-center gap-1" role="tablist" aria-label="Write or preview">
            {(
              [
                ["Write", false],
                ["Preview", true],
              ] as const
            ).map(([label, p]) => (
              <button key={label} type="button" role="tab" aria-selected={preview === p} onClick={() => setPreview(p)} className={`-mb-px h-7 border-b px-2 text-[12px] transition-colors ${preview === p ? "border-fg text-fg" : "border-transparent text-muted hover:text-fg"}`}>
                {label}
              </button>
            ))}
          </div>
          <button type="button" disabled={!draft.tag.trim() || generating} onClick={() => void generate()} className="-mb-px ml-auto h-7 px-2 text-[12px] text-muted hover:text-fg disabled:opacity-40">
            {generating ? "Generating…" : "Generate notes"}
          </button>
        </div>
        {preview ? (
          <div className="min-h-40 px-4 py-3" role="tabpanel" aria-label="Preview">
            {draft.body.trim() ? <Markdown source={draft.body} repo={repo} className="text-[14px]" /> : <p className="text-[13px] text-subtle">Nothing to preview.</p>}
          </div>
        ) : (
          <textarea
            aria-label="Release notes"
            className="block min-h-40 w-full resize-y bg-transparent px-4 py-3 text-[13.5px] outline-none placeholder:text-subtle"
            value={draft.body}
            onChange={(e) => set({ body: e.target.value })}
            placeholder="What changed, in markdown"
          />
        )}
      </div>
      <label className="flex items-center gap-2 text-[13px] text-muted">
        <input type="checkbox" checked={draft.prerelease} onChange={(e) => set({ prerelease: e.target.checked })} />
        A pre-release: not ready for production, never the latest
      </label>
      <ErrorNote error={error} />
      <div className="flex flex-wrap items-center gap-2">
        <button type="submit" className={primary} disabled={!ready}>
          {release ? "Save" : "Publish release"}
        </button>
        {!release && (
          <button type="button" className={btn} disabled={!ready} onClick={() => void save(true)}>
            Save draft
          </button>
        )}
        <button
          type="button"
          className={btn}
          disabled={busy}
          onClick={() => {
            if (release) done();
            onCancel();
          }}
        >
          Cancel
        </button>
      </div>
    </form>
  );
}
