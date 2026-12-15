import { useBlocker, useNavigate } from "@tanstack/react-router";
import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { Link } from "@/components/link";
import { codeApi, type Repo } from "@/lib/code-api";
import { useLeaveGuard } from "@/lib/drafts";
import { commitTitle, editable, indentUnit, newFilePath, saved, tabEdit, type Ending } from "@/lib/file-edit";
import { blockerCopy } from "@/lib/queue-blockers";
import { canChange, useViewer } from "@/lib/viewer";
import { btn, Connecting, ErrorNote, input, panel, primary } from "@/components/ui";
import { confirmAction } from "@/components/confirm-dialog";
import { blobHref, changeHref, editHref, treeHref } from "./paths";

/** What the editor opened: the changeset it read (the write's base), the text, and the file's mode. */
interface Opened extends Ending {
  base: string;
  text: string;
  mode: string;
}

/**
 * A file edited in the browser (GitHub's pencil), or a new one made in a folder (`created`: `path`
 * is the folder): committed straight to the branch it's on, or, on the default branch, proposed as
 * a pull request (a change always goes to the default branch: from another branch it would carry
 * that branch's whole work). Only a branch is edited. The write's base is the changeset the file
 * was read at, so someone else's landing since merges in (or comes back as a conflict) rather than
 * being overwritten.
 */
export function FileEdit({ repo, rev, path, created }: { repo: Repo; rev: string; path: string; created: boolean }) {
  const viewer = useViewer();
  const writer = canChange(viewer, repo);
  const navigate = useNavigate();
  const name = path.split("/").pop() ?? "";
  const dir = created ? path : path.slice(0, Math.max(0, path.length - name.length - 1));
  const [opened, setOpened] = useState<Opened | { why: string } | null>(null);
  const [branch, setBranch] = useState<boolean | null>(null);
  const [text, setText] = useState("");
  const [fileName, setFileName] = useState("");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [how, setHow] = useState<"direct" | "change">("direct");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!writer) return;
    let alive = true;
    (async () => {
      // The folder's listing gives the changeset both reads are at, and the file's mode (kept).
      const tree = await codeApi.tree(repo.full_name, rev, dir);
      if (created) return { base: tree.changeset, text: "", crlf: false, bom: false, mixed: false, mode: "100644" };
      const entry = tree.entries.find((e) => e.name === name);
      if (!entry) return { why: "There's no such file here." };
      if (entry.kind !== "file") return { why: entry.kind === "symlink" ? "It's a symbolic link." : "It isn't a file." };
      const blob = await codeApi.blob(repo.full_name, tree.changeset, path);
      if (!blob) return { why: "There's no such file here." };
      const e = editable(blob.bytes);
      return "why" in e ? e : { base: tree.changeset, ...e, mode: entry.mode };
    })().then(
      (o) => {
        if (!alive) return;
        setOpened(o);
        if ("text" in o) setText(o.text);
      },
      (e) => alive && setOpened({ why: `Couldn't read it: ${(e as Error).message}` }),
    );
    // Only a branch is edited (a tag or a changeset sends you to the default branch).
    codeApi.refs(repo.full_name).then(
      (refs) => alive && setBranch(refs.some((r) => r.name === rev && !r.name.startsWith("refs/"))),
      () => alive && setBranch(false),
    );
    return () => {
      alive = false;
    };
  }, [writer, repo.full_name, rev, path, dir, name, created]);

  const ready = opened && "base" in opened ? opened : null;
  const target = created ? newFilePath(dir, fileName) : { path };
  const changed = !!ready && (created ? "path" in target : text !== ready.text);
  const proposes = rev === repo.default_branch;
  useLeaveGuard(changed && !busy);
  // Leaving through a link asks too (the guard above is the tab's own close and reload).
  const unsaved = useRef(false);
  unsaved.current = changed;
  // While a write goes out, its own navigation (to the file, the change) doesn't ask.
  const saving = useRef(false);
  useBlocker({
    shouldBlockFn: async () => unsaved.current && !saving.current && !(await confirmAction("Leave this page? Your edits aren't saved.", { action: "Leave", keep: "Stay" })),
    enableBeforeUnload: false,
  });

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
    const edit = tabEdit(text, el.selectionStart, el.selectionEnd, indentUnit(text, created && "path" in target ? target.path : path), e.shiftKey);
    el.setSelectionRange(edit.from, edit.to);
    if (!document.execCommand?.("insertText", false, edit.insert)) setText(text.slice(0, edit.from) + edit.insert + text.slice(edit.to));
    requestAnimationFrame(() => el.setSelectionRange(...edit.select));
  };

  const submit = async () => {
    if (!ready || !("path" in target) || busy) return;
    const subject = title.trim() || commitTitle(target.path, created);
    const message = body.trim() ? `${subject}\n\n${body.trim()}` : subject;
    const files = { [target.path]: { content: saved(text, ready), mode: ready.mode as "100644" | "100755" } };
    setBusy(true);
    setError(null);
    try {
      // A new file never takes the place of one that's there (a write would replace it).
      if (created && (await codeApi.blobHead(repo.full_name, ready.base, target.path))) {
        return setError(`There's already a file at ${target.path}: edit that one instead.`);
      }
      saving.current = true;
      if (how === "change" && proposes) {
        const c = await codeApi.createChange(repo.full_name, { title: subject, body: body.trim() || undefined, base: ready.base, message, files });
        return void navigate({ href: changeHref(repo.full_name, c.number ?? "") });
      }
      const r = await codeApi.land(repo.full_name, { base: ready.base, message, files, ref: rev });
      if (r.status === "landed") return void navigate({ href: blobHref(repo.full_name, rev, target.path) });
      if (r.status === "queued") return void navigate({ href: changeHref(repo.full_name, r.change.number ?? "") });
      setError(
        r.status === "conflict"
          ? `${rev} changed ${r.paths.join(", ")} since you opened it: copy your text, reload, and edit it again.`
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

  if (viewer.status === "checking") return <Connecting shape="detail" label="Checking who you are…" />;
  if (!writer) {
    return (
      <p className={`${panel} px-5 py-6 text-[13px] text-muted`}>
        Only people who can change {repo.full_name} edit its files here. You can still{" "}
        <Link href={created ? treeHref(repo.full_name, rev, path) : blobHref(repo.full_name, rev, path)} className="text-accent hover:underline">
          read it
        </Link>
        .
      </p>
    );
  }
  if (!opened) return <Connecting shape="detail" label={`Reading ${created ? "the folder" : name}…`} />;
  if ("why" in opened) {
    return (
      <p className={`${panel} px-5 py-6 text-[13px] text-muted`}>
        {name} can't be edited here. {opened.why}
      </p>
    );
  }

  const back = created ? treeHref(repo.full_name, rev, path) : blobHref(repo.full_name, rev, path);
  // A tag or a changeset isn't edited: its file on the default branch is.
  if (branch === false) {
    return (
      <p className={`${panel} px-5 py-6 text-[13px] text-muted`}>
        {rev} isn&apos;t a branch, so nothing can be committed to it.{" "}
        <Link href={editHref(repo.full_name, repo.default_branch, path, created)} className="text-accent hover:underline">
          Edit it on {repo.default_branch}
        </Link>{" "}
        instead.
      </p>
    );
  }
  const nameError = created && fileName && "why" in target ? target.why : null;
  return (
    <div className="space-y-4">
      <div className="flex min-w-0 flex-wrap items-center gap-x-1 gap-y-2 font-mono text-[13px]">
        <span className="text-subtle">{repo.name}/</span>
        {dir && <span className="text-subtle">{dir}/</span>}
        {created ? (
          <input
            value={fileName}
            onChange={(e) => setFileName(e.target.value)}
            placeholder="Name your file…"
            aria-label="File name"
            aria-invalid={!!nameError}
            aria-describedby={nameError ? "file-name-error" : undefined}
            autoFocus
            className={`${input} w-64 font-mono`}
          />
        ) : (
          <span className="text-fg">{name}</span>
        )}
        <span className="ml-2 font-sans text-[12px] text-subtle">in {rev}</span>
      </div>
      {nameError && (
        <p id="file-name-error" className="text-[12px] text-danger">
          {nameError}
        </p>
      )}
      {opened.mixed && <p className="text-[12px] text-subtle">This file mixes Windows and Unix line endings: saving writes every line with Unix&apos;s.</p>}
      <textarea
        value={text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={onKeyDown}
        aria-label={created ? "The new file's text" : `The text of ${name}`}
        spellCheck={false}
        wrap="off"
        autoFocus={!created}
        className="h-[60vh] min-h-48 w-full resize-y rounded-xl border border-line bg-bg p-4 font-mono text-[12.5px] leading-5 outline-none transition focus:border-line-2"
      />
      <p className="text-[11.5px] text-subtle">Tab indents and Shift+Tab outdents the selected lines; Esc, then Tab, leaves the editor.</p>
      <section className={`${panel} space-y-3 p-5`}>
        <h2 className="text-[14px] font-semibold tracking-[-0.015em]">{how === "change" && proposes ? "Propose changes" : "Commit changes"}</h2>
        <input value={title} onChange={(e) => setTitle(e.target.value)} placeholder={"path" in target ? commitTitle(target.path, created) : "Commit message"} aria-label="Commit message" className={`${input} w-full`} />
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
          <button type="button" onClick={submit} disabled={!changed || busy || branch === null} className={primary}>
            {busy ? "Saving…" : how === "change" && proposes ? "Propose changes" : "Commit changes"}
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
