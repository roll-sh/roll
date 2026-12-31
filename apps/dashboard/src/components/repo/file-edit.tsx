import { useBlocker, useNavigate } from "@tanstack/react-router";
import { Upload, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { Link } from "@/components/link";
import { FileDiffView } from "@/components/code/diff";
import { Markdown } from "@/components/code/markdown";
import { codeApi, type FileWrite, type Repo, type TreeEntry } from "@/lib/code-api";
import { newKey } from "@/lib/bots-api";
import { diffLines, toPatch } from "@/lib/diff";
import { useLeaveGuard } from "@/lib/drafts";
import { commitTitle, editable, indentUnit, newFilePath, saved, tabEdit, toBase64, uploadProblem, type Ending } from "@/lib/file-edit";
import { blockerCopy } from "@/lib/queue-blockers";
import { formatBytes } from "@/lib/roll-api";
import { canChange, useViewer } from "@/lib/viewer";
import { btn, Connecting, danger, ErrorNote, input, panel, primary } from "@/components/ui";
import { confirmAction } from "@/components/confirm-dialog";
import { blobHref, changeHref, editHref, treeHref } from "./paths";
import { EditorPaint, useEditorTokens } from "./editor-paint";

/** What the page does: edit a file, make one or upload some in a folder, or delete one. */
export type EditMode = "edit" | "new" | "delete" | "upload";

/** What it opened: the changeset it read (the write's base); the file's text and mode, or the folder's entries. */
type Opened = { base: string; entries: TreeEntry[] } & ({ kind: "folder" } | ({ kind: "file"; text: string; mode: string } & Ending) | { kind: "gone"; mode: string; size: number | null });

const VERB: Record<EditMode, string> = { edit: "edited", new: "made", delete: "deleted", upload: "uploaded" };

/**
 * A file edited in the browser (GitHub's pencil), deleted, made, or files uploaded to a folder
 * (`new` and `upload`: `path` is the folder): committed straight to the branch it's on, or, on the
 * default branch, proposed as a pull request (a change always goes to the default branch: from
 * another branch it would carry that branch's whole work). Only a branch is changed. The write's
 * base is the changeset the folder was read at, so someone else's landing since merges in (or comes
 * back as a conflict) rather than being overwritten.
 */
export function FileEdit({ repo, rev, path, mode }: { repo: Repo; rev: string; path: string; mode: EditMode }) {
  const viewer = useViewer();
  const writer = canChange(viewer, repo);
  const navigate = useNavigate();
  const inFolder = mode === "new" || mode === "upload";
  const name = path.split("/").pop() ?? "";
  const dir = inFolder ? path : path.slice(0, Math.max(0, path.length - name.length - 1));
  const [opened, setOpened] = useState<Opened | { why: string } | null>(null);
  const [branch, setBranch] = useState<boolean | null>(null);
  const [text, setText] = useState("");
  const [fileName, setFileName] = useState("");
  // Editing: the file's name, a new one renames it (GitHub's editor).
  const [newName, setNewName] = useState(name);
  const [uploads, setUploads] = useState<File[]>([]);
  // What the editor shows: the text, the changes it makes, or (Markdown) the text as it reads.
  const [view, setView] = useState<"edit" | "changes" | "rendered">("edit");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [how, setHow] = useState<"direct" | "change">("direct");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!writer) return;
    let alive = true;
    (async (): Promise<Opened | { why: string }> => {
      // The folder's listing gives the changeset every read is at, and a file's mode (kept).
      const tree = await codeApi.tree(repo.full_name, rev, dir);
      const base = { base: tree.changeset, entries: tree.entries };
      if (inFolder) return { ...base, kind: "folder" };
      const entry = tree.entries.find((e) => e.name === name);
      if (!entry) return { why: "There's no such file here." };
      if (mode === "delete") return entry.kind === "dir" || entry.kind === "submodule" ? { why: "It isn't a file." } : { ...base, kind: "gone", mode: entry.mode, size: entry.size };
      if (entry.kind !== "file") return { why: entry.kind === "symlink" ? "It's a symbolic link." : "It isn't a file." };
      const blob = await codeApi.blob(repo.full_name, tree.changeset, path);
      if (!blob) return { why: "There's no such file here." };
      const e = editable(blob.bytes);
      return "why" in e ? e : { ...base, kind: "file", ...e, mode: entry.mode };
    })().then(
      (o) => {
        if (!alive) return;
        setOpened(o);
        if ("kind" in o && o.kind === "file") setText(o.text);
      },
      (e) => alive && setOpened({ why: `Couldn't read it: ${(e as Error).message}` }),
    );
    // Only a branch is changed (a tag or a changeset sends you to the default branch).
    codeApi.refs(repo.full_name).then(
      (refs) => alive && setBranch(refs.some((r) => r.name === rev && !r.name.startsWith("refs/"))),
      () => alive && setBranch(false),
    );
    return () => {
      alive = false;
    };
  }, [writer, repo.full_name, rev, path, dir, name, mode, inFolder]);

  const ready = opened && "base" in opened ? opened : null;
  const target = mode === "new" ? newFilePath(dir, fileName) : mode === "edit" && newName !== name ? newFilePath(dir, newName) : { path };
  const renamed = mode === "edit" && "path" in target && target.path !== path;
  const tooMuch = mode === "upload" ? uploadProblem(uploads, ready?.entries) : null;
  const changed =
    !!ready &&
    (mode === "edit" ? ready.kind === "file" && "path" in target && (text !== ready.text || renamed) : mode === "new" ? "path" in target : mode === "upload" ? uploads.length > 0 && !tooMuch : true);
  // A delete has nothing typed but its message: that's what leaving would lose.
  const typed = mode === "delete" ? !!(title.trim() || body.trim()) : changed;
  const proposes = rev === repo.default_branch;
  useLeaveGuard(typed && !busy);
  // Leaving through a link asks too (the guard above is the tab's own close and reload).
  const unsaved = useRef(false);
  unsaved.current = typed;
  // While a write goes out, its own navigation (to the file, the change) doesn't ask.
  const saving = useRef(false);
  // A landing that got no answer, by its name: the same one pressed again is the same landing.
  const asked = useRef<{ what: string; key: string } | null>(null);
  useBlocker({
    shouldBlockFn: async () => unsaved.current && !saving.current && !(await confirmAction("Leave this page? Your changes aren't saved.", { action: "Leave", keep: "Stay" })),
    enableBeforeUnload: false,
  });

  // The edit's diff against the file as it was read (on demand), its last line's newline apart: a
  // final newline is no line of its own, and adding or taking it away is said under the diff.
  const diff = useMemo(() => {
    if (view !== "changes" || !(mode === "new" || (mode === "edit" && ready?.kind === "file"))) return null;
    // A new file's changes are its lines, all added.
    const before = mode === "edit" && ready?.kind === "file" ? ready.text : "";
    const [was, now] = [before.endsWith("\n"), text.endsWith("\n")];
    const [a, b] = [was ? before.slice(0, -1) : before, now ? text.slice(0, -1) : text];
    // An empty file has no lines (not one empty line to remove or keep).
    const all = (t: string, kind: "add" | "del") => t.split("\n").map((line, i) => ({ kind, text: line, old: kind === "del" ? i + 1 : null, new: kind === "add" ? i + 1 : null }));
    const rows = before === "" ? (text === "" ? [] : all(b, "add")) : text === "" ? all(a, "del") : diffLines(a, b);
    return { ...toPatch(rows), eol: mode === "new" || was === now ? null : now ? "adds" : "removes" };
  }, [view, mode, ready, text]);
  // A Markdown file reads as it renders too (GitHub's editor's Preview).
  const markdown = /\.(md|markdown|mdx)$/i.test("path" in target ? target.path : path);
  const views = [
    { key: "edit" as const, label: "Edit" },
    { key: "changes" as const, label: "Preview changes" },
    ...(markdown ? [{ key: "rendered" as const, label: "Preview" }] : []),
  ];

  const gutter = useRef<HTMLDivElement>(null);
  // The text's colours, drawn behind the textarea (its own text then transparent).
  const paint = useRef<HTMLPreElement>(null);
  const tokens = useEditorTokens(text, "path" in target ? target.path : path);
  const lineCount = useMemo(() => {
    let n = 1;
    for (let i = text.indexOf("\n"); i !== -1; i = text.indexOf("\n", i + 1)) n++;
    return n;
  }, [text]);
  const numbers = useMemo(() => Array.from({ length: lineCount }, (_, i) => i + 1).join("\n"), [lineCount]);

  // Tab indents and Shift+Tab outdents (each selected line; the file's own tab or spaces), made
  // through the browser so Undo takes it back. Esc, then Tab, leaves the editor.
  const escaped = useRef(false);
  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === "Escape") escaped.current = true;
    if (e.key !== "Tab" || e.metaKey || e.ctrlKey || e.altKey || escaped.current) {
      if (e.key !== "Escape") escaped.current = false;
      return;
    }
    e.preventDefault();
    const el = e.currentTarget;
    const edit = tabEdit(text, el.selectionStart, el.selectionEnd, indentUnit(text, "path" in target ? target.path : path), e.shiftKey);
    el.setSelectionRange(edit.from, edit.to);
    if (!document.execCommand?.("insertText", false, edit.insert)) setText(text.slice(0, edit.from) + edit.insert + text.slice(edit.to));
    requestAnimationFrame(() => el.setSelectionRange(...edit.select));
  };

  /** What the commit writes, by path. */
  const writes = async (base: Opened): Promise<Record<string, FileWrite>> => {
    if (mode === "delete") return { [path]: { delete: true } };
    if (mode === "upload") {
      const out: Record<string, FileWrite> = {};
      for (const f of uploads) {
        // A file it replaces keeps its mode (a script stays executable).
        const was = base.entries.find((e) => e.name === f.name && e.kind === "file");
        out[dir ? `${dir}/${f.name}` : f.name] = { content_b64: toBase64(new Uint8Array(await f.arrayBuffer())), ...(was ? { mode: was.mode } : {}) };
      }
      return out;
    }
    if (!("path" in target)) return {};
    const ending = base.kind === "file" ? base : { crlf: false, bom: false };
    const file = { [target.path]: { content: saved(text, ending), mode: base.kind === "file" ? base.mode : "100644" } };
    // A rename writes the file at its new name and takes it away from the old, in one commit.
    return renamed ? { ...file, [path]: { delete: true } } : file;
  };

  const submit = async () => {
    if (!ready || !changed || busy) return;
    setBusy(true);
    setError(null);
    try {
      const files = await writes(ready);
      const paths = Object.keys(files);
      // The file written (a rename's target, not the old name: an all-digit name sorts first).
      const written = "path" in target && (mode === "edit" || mode === "new") ? target.path : paths[0];
      const subject = title.trim() || commitTitle(mode, mode === "edit" || mode === "new" ? [written] : paths, renamed ? path : undefined);
      const message = body.trim() ? `${subject}\n\n${body.trim()}` : subject;
      // A new or renamed file never takes the place of one that's there (a write would replace it).
      // Nor a folder's place (the HEAD answers files only): its own folder's listing says.
      const folder = ready.entries.some((e) => e.kind !== "file" && e.path === written);
      if ((mode === "new" || renamed) && (folder || (await codeApi.blobHead(repo.full_name, ready.base, written)))) {
        return setError(`There's already a ${folder ? "folder" : "file"} at ${written}: ${renamed || folder ? "name it something else" : "edit that one instead"}.`);
      }
      saving.current = true;
      if (how === "change" && proposes) {
        const c = await codeApi.createChange(repo.full_name, { title: subject, body: body.trim() || undefined, base: ready.base, message, files });
        return void navigate({ href: changeHref(repo.full_name, c.number ?? "") });
      }
      const landing = { base: ready.base, message, files, ref: rev };
      const what = JSON.stringify(landing);
      if (asked.current?.what !== what) asked.current = { what, key: newKey() };
      const r = await codeApi.land(repo.full_name, landing, asked.current.key);
      asked.current = null;
      if (r.status === "landed") return void navigate({ href: mode === "edit" || mode === "new" ? blobHref(repo.full_name, rev, written) : treeHref(repo.full_name, rev, dir) });
      if (r.status === "queued") return void navigate({ href: changeHref(repo.full_name, r.change.number ?? "") });
      setError(
        r.status === "conflict"
          ? `${rev} changed ${r.paths.join(", ")} since you opened it: ${mode === "edit" ? "copy your text, reload, and edit it again" : "reload and try again"}.`
          : `It can't land on ${rev}: ${r.blockers.map((b) => blockerCopy(b).title).join(", ") || r.error}.${proposes ? " Open a pull request with it instead." : ""}`,
      );
      saving.current = false;
    } catch (e) {
      saving.current = false;
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const back = inFolder ? treeHref(repo.full_name, rev, path) : blobHref(repo.full_name, rev, path);
  if (viewer.status === "checking") return <Connecting shape="detail" label="Checking who you are…" />;
  if (!writer) {
    return (
      <p className={`${panel} px-5 py-6 text-[13px] text-muted`}>
        Only people who can change {repo.full_name} change its files here. You can still{" "}
        <Link href={back} className="text-accent hover:underline">
          read it
        </Link>
        .
      </p>
    );
  }
  if (!opened) return <Connecting shape="detail" label={`Reading ${inFolder ? "the folder" : name}…`} />;
  if ("why" in opened) {
    return (
      <p className={`${panel} px-5 py-6 text-[13px] text-muted`}>
        {name} can&apos;t be {VERB[mode]} here. {opened.why}
      </p>
    );
  }
  // A tag or a changeset isn't changed: its file on the default branch is.
  if (branch === false) {
    return (
      <p className={`${panel} px-5 py-6 text-[13px] text-muted`}>
        {rev} isn&apos;t a branch, so nothing can be committed to it.{" "}
        <Link href={editHref(repo.full_name, repo.default_branch, path, mode)} className="text-accent hover:underline">
          Do it on {repo.default_branch}
        </Link>{" "}
        instead.
      </p>
    );
  }
  const nameError = (mode === "new" ? !!fileName : mode === "edit") && "why" in target ? target.why : null;
  const placeholder = commitTitle(mode, mode === "upload" ? uploads.map((f) => f.name) : "path" in target ? [target.path] : [], renamed ? path : undefined);
  return (
    <div className="space-y-4">
      <div className="flex min-w-0 flex-wrap items-center gap-x-1 gap-y-2 font-mono text-[13px]">
        <span className="text-subtle">{repo.name}/</span>
        {dir && <span className="text-subtle">{dir}/</span>}
        {mode === "new" || mode === "edit" ? (
          <input
            value={mode === "new" ? fileName : newName}
            onChange={(e) => (mode === "new" ? setFileName : setNewName)(e.target.value)}
            placeholder="Name your file…"
            aria-label={mode === "new" ? "File name" : "File name (a new one renames it)"}
            aria-invalid={!!nameError}
            aria-describedby={nameError ? "file-name-error" : undefined}
            autoFocus={mode === "new"}
            className={`${input} w-64 font-mono`}
          />
        ) : (
          mode !== "upload" && <span className={mode === "delete" ? "text-danger line-through" : "text-fg"}>{name}</span>
        )}
        <span className="ml-2 font-sans text-[12px] text-subtle">in {rev}</span>
      </div>
      {nameError && (
        <p id="file-name-error" className="text-[12px] text-danger">
          {nameError}
        </p>
      )}
      {mode === "delete" && ready?.kind === "gone" && (
        <p className={`${panel} px-5 py-4 text-[13px] text-muted`}>
          This deletes <span className="font-mono text-[12px] text-fg">{path}</span>
          {ready.size != null && <> ({formatBytes(ready.size)})</>} from {rev}. Its history stays.
        </p>
      )}
      {mode === "upload" && ready && <Uploads files={uploads} onFiles={setUploads} entries={ready.entries} problem={tooMuch} />}
      {(mode === "edit" || mode === "new") && (
        <>
          {ready?.kind === "file" && ready.mixed && <p className="text-[12px] text-subtle">This file mixes Windows and Unix line endings: saving writes every line with Unix&apos;s.</p>}
          <div
            className="flex rounded-lg border border-line bg-panel p-0.5 text-[12px] w-fit"
            role="radiogroup"
            aria-label="Editor view"
            // A radio group's keys: the arrows move between them (one tab stop for all).
            onKeyDown={(e) => {
              const step = e.key === "ArrowRight" || e.key === "ArrowDown" ? 1 : e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 0;
              if (!step) return;
              e.preventDefault();
              const at = (views.findIndex((v) => v.key === view) + step + views.length) % views.length;
              setView(views[at].key);
              e.currentTarget.querySelectorAll<HTMLButtonElement>('[role="radio"]')[at]?.focus();
            }}
          >
            {views.map((v) => (
              <button
                key={v.key}
                type="button"
                role="radio"
                aria-checked={view === v.key}
                tabIndex={view === v.key ? 0 : -1}
                onClick={() => setView(v.key)}
                className={`rounded-md px-2.5 py-1 transition ${view === v.key ? "bg-panel-2 text-fg" : "text-subtle hover:text-fg"}`}
              >
                {v.label}
              </button>
            ))}
          </div>
          {view === "rendered" && (
            <div className={`${panel} min-h-48 px-6 py-5`}>
              {text.trim() ? <Markdown source={text} className="text-[14px]" /> : <p className="text-[13px] text-subtle">Nothing to preview yet.</p>}
            </div>
          )}
          {diff &&
            (diff.patch ? (
              <>
                <FileDiffView file={{ path, old_path: null, change: "modified", mode: null, old_mode: null, binary: false, additions: diff.additions, deletions: diff.deletions, patch: diff.patch }} />
                {diff.eol && <p className="text-[12px] text-subtle">It {diff.eol} the newline at the end of the file.</p>}
              </>
            ) : (
              <p className={`${panel} px-5 py-6 text-[13px] text-subtle`}>{diff.eol ? `It only ${diff.eol} the newline at the end of the file.` : "No changes yet."}</p>
            ))}
          {/* Kept while a preview shows: its undo, caret and scroll stay. */}
          <div hidden={view !== "edit"}>
            <>
              {/* Line numbers beside the text (one text node, moved with its scroll), as wide as the last. */}
              <div className="flex h-[60vh] min-h-48 resize-y overflow-hidden rounded-xl border border-line bg-bg transition focus-within:border-line-2">
                <div aria-hidden className="shrink-0 overflow-hidden border-r border-line py-4 pr-3 pl-4 text-right font-mono text-[12.5px] leading-5 text-subtle select-none">
                  <div ref={gutter} className="whitespace-pre" style={{ minWidth: `${String(lineCount).length}ch` }}>
                    {numbers}
                  </div>
                </div>
                <div className="relative h-full min-w-0 flex-1 overflow-hidden">
                  {tokens && <EditorPaint ref={paint} text={text} tokens={tokens} />}
                  <textarea
                    value={text}
                    onChange={(e) => setText(e.target.value)}
                    onKeyDown={onKeyDown}
                    onScroll={(e) => {
                      const { scrollTop, scrollLeft } = e.currentTarget;
                      if (gutter.current) gutter.current.style.transform = `translateY(${-scrollTop}px)`;
                      if (paint.current) paint.current.style.transform = `translate(${-scrollLeft}px, ${-scrollTop}px)`;
                    }}
                    aria-label={mode === "new" ? "The new file's text" : `The text of ${name}`}
                    aria-describedby="editor-keys"
                    spellCheck={false}
                    wrap="off"
                    autoFocus={mode === "edit"}
                    className={`relative block h-full w-full resize-none bg-transparent p-4 font-mono text-[12.5px] leading-5 outline-none ${tokens ? "text-transparent caret-[var(--fg)] selection:bg-accent/25" : ""}`}
                  />
                </div>
              </div>
              <p id="editor-keys" className="mt-2 text-[11.5px] text-subtle">
                Tab indents and Shift+Tab outdents the selected lines; Esc, then Tab, leaves the editor.
              </p>
            </>
          </div>
        </>
      )}
      <section className={`${panel} space-y-3 p-5`}>
        <h2 className="text-[14px] font-semibold tracking-[-0.015em]">{how === "change" && proposes ? "Propose changes" : "Commit changes"}</h2>
        <input value={title} onChange={(e) => setTitle(e.target.value)} placeholder={placeholder || "Commit message"} aria-label="Commit message" className={`${input} w-full`} />
        <textarea value={body} onChange={(e) => setBody(e.target.value)} placeholder="An extended description (optional)" aria-label="Extended description" rows={3} className={`${input} w-full resize-y`} />
        {/* A pull request goes to the default branch: offered there only (from another branch it
            would carry that branch's whole work). */}
        {proposes ? (
          <fieldset className="space-y-1.5 text-[13px]">
            <legend className="sr-only">Where it goes</legend>
            <label className="flex cursor-pointer items-start gap-2">
              <input type="radio" name="how" checked={how === "direct"} onChange={() => setHow("direct")} className="mt-1 accent-[var(--accent)]" />
              <span>
                Commit directly to <span className="font-mono text-[12px]">{rev}</span>
              </span>
            </label>
            <label className="flex cursor-pointer items-start gap-2">
              <input type="radio" name="how" checked={how === "change"} onChange={() => setHow("change")} className="mt-1 accent-[var(--accent)]" />
              <span>Open a pull request with it</span>
            </label>
          </fieldset>
        ) : (
          <p className="text-[12.5px] text-muted">
            It&apos;s committed to <span className="font-mono text-[12px]">{rev}</span>, which its pull request (if it has one) brings along.
          </p>
        )}
        <div className="flex items-center gap-2 pt-1">
          <button type="button" onClick={submit} disabled={!changed || busy || branch === null} className={mode === "delete" && how === "direct" ? danger : primary}>
            {busy ? "Saving…" : how === "change" && proposes ? "Propose changes" : mode === "delete" ? "Delete it" : "Commit changes"}
          </button>
          <Link href={back} className={btn}>
            Cancel
          </Link>
        </div>
        <ErrorNote error={error} />
      </section>
    </div>
  );
}

/** Files to upload: picked or dropped, each listed with its size and whether it replaces one here. */
function Uploads({ files, onFiles, entries, problem }: { files: File[]; onFiles: (f: File[]) => void; entries: TreeEntry[]; problem: string | null }) {
  const picker = useRef<HTMLInputElement>(null);
  const [over, setOver] = useState(false);
  const [folders, setFolders] = useState<string[]>([]);
  // A name picked twice keeps the last one.
  const uploadsWithout = (names: string[]) => files.filter((f) => !names.includes(f.name));
  const add = (list: FileList | null) => {
    if (!list) return;
    setFolders([]);
    onFiles([...uploadsWithout([...list].map((f) => f.name)), ...list]);
  };
  return (
    <div className="space-y-3">
      <div
        onDragOver={(e) => {
          e.preventDefault();
          setOver(true);
        }}
        onDragLeave={() => setOver(false)}
        onDrop={(e) => {
          e.preventDefault();
          setOver(false);
          // A dropped folder comes as a file of no bytes that can't be read: named, and left out.
          const dirs = [...e.dataTransfer.items].filter((i) => i.webkitGetAsEntry?.()?.isDirectory).map((i) => i.getAsFile()?.name ?? "");
          setFolders(dirs);
          const files = [...e.dataTransfer.files].filter((f) => !dirs.includes(f.name));
          onFiles([...uploadsWithout(files.map((f) => f.name)), ...files]);
        }}
        className={`flex flex-col items-center gap-2 rounded-xl border border-dashed px-6 py-10 text-center transition-colors ${over ? "border-accent bg-accent/5" : "border-line-2 bg-panel"}`}
      >
        <Upload className="size-4 text-subtle" strokeWidth={1.5} />
        <p className="text-[13px] text-muted">Drop files here, or</p>
        <button type="button" onClick={() => picker.current?.click()} className={btn}>
          Choose files
        </button>
        <input ref={picker} type="file" multiple hidden onChange={(e) => (add(e.currentTarget.files), (e.currentTarget.value = ""))} aria-label="Files to upload" />
      </div>
      {files.length > 0 && (
        <ul className={`${panel} divide-y divide-line`} aria-label="Files to upload">
          {files.map((f) => {
            const replaces = entries.some((e) => e.name === f.name && e.kind === "file");
            return (
              <li key={f.name} className="flex items-center gap-3 px-4 py-2 text-[13px]">
                <span className="min-w-0 flex-1 truncate font-mono text-[12px]">{f.name}</span>
                {replaces && <span className="text-[11.5px] text-subtle">replaces the file here</span>}
                <span className="font-mono text-[11.5px] text-subtle tabular-nums">{formatBytes(f.size)}</span>
                <button type="button" onClick={() => onFiles(files.filter((x) => x !== f))} aria-label={`Leave out ${f.name}`} className="grid size-6 place-items-center rounded-md text-subtle hover:bg-fg/[0.06] hover:text-fg">
                  <X className="size-3.5" strokeWidth={1.5} />
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {folders.length > 0 && <p className="text-[12px] text-subtle">Folders aren&apos;t uploaded here ({folders.join(", ")}): drop the files in them.</p>}
      {problem && (
        <p role="alert" className="text-[12px] text-danger">
          {problem}
        </p>
      )}
    </div>
  );
}
