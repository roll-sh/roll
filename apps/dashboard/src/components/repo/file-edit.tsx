import { useNavigate } from "@tanstack/react-router";
import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { Link } from "@/components/link";
import { codeApi, type Repo } from "@/lib/code-api";
import { useLeaveGuard } from "@/lib/drafts";
import { commitTitle, editable, newFilePath, saved } from "@/lib/file-edit";
import { blockerCopy } from "@/lib/queue-blockers";
import { canChange, useViewer } from "@/lib/viewer";
import { btn, Connecting, ErrorNote, input, panel, primary } from "@/components/ui";
import { blobHref, changeHref, treeHref } from "./paths";

/** What the editor opened: the changeset it read (the write's base), the text, and the file's mode. */
interface Opened {
  base: string;
  text: string;
  crlf: boolean;
  mode: string;
}

/**
 * A file edited in the browser (GitHub's pencil), or a new one made in a folder (`created`: `path`
 * is the folder): committed straight to the branch it's on, or proposed as a pull request. The
 * write's base is the changeset the file was read at, so someone else's landing since merges in
 * (or comes back as a conflict) rather than being overwritten.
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
      if (created) return { base: tree.changeset, text: "", crlf: false, mode: "100644" };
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
    // Only a branch takes a commit; a tag or a changeset takes a pull request.
    codeApi.refs(repo.full_name).then(
      (refs) => {
        if (!alive) return;
        const on = refs.some((r) => r.name === rev && !r.name.startsWith("refs/"));
        setBranch(on);
        if (!on) setHow("change");
      },
      () => alive && setBranch(false),
    );
    return () => {
      alive = false;
    };
  }, [writer, repo.full_name, rev, path, dir, name, created]);

  const ready = opened && "base" in opened ? opened : null;
  const target = created ? newFilePath(dir, fileName) : { path };
  const changed = !!ready && (created ? "path" in target : text !== ready.text);
  useLeaveGuard(changed && !busy);

  // Tab indents (a tab, or the file's own two or four spaces); Esc then Tab leaves the editor.
  const escaped = useRef(false);
  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === "Escape") escaped.current = true;
    if (e.key !== "Tab" || e.shiftKey || e.metaKey || e.ctrlKey || e.altKey || escaped.current) {
      if (e.key !== "Escape") escaped.current = false;
      return;
    }
    e.preventDefault();
    const indent = /^\t/m.test(text) || !/^ {2}/m.test(text) ? "\t" : /^ {4}/m.test(text) ? "    " : "  ";
    const el = e.currentTarget;
    const [a, b] = [el.selectionStart, el.selectionEnd];
    const next = text.slice(0, a) + indent + text.slice(b);
    setText(next);
    requestAnimationFrame(() => el.setSelectionRange(a + indent.length, a + indent.length));
  };

  const submit = async () => {
    if (!ready || !("path" in target) || busy) return;
    const subject = title.trim() || commitTitle(target.path, created);
    const message = body.trim() ? `${subject}\n\n${body.trim()}` : subject;
    const files = { [target.path]: { content: saved(text, ready.crlf), mode: ready.mode as "100644" | "100755" } };
    setBusy(true);
    setError(null);
    try {
      if (how === "change") {
        const c = await codeApi.createChange(repo.full_name, { title: subject, body: body.trim() || undefined, base: ready.base, message, files });
        return void navigate({ href: changeHref(repo.full_name, c.number ?? "") });
      }
      const r = await codeApi.land(repo.full_name, { base: ready.base, message, files, ref: rev });
      if (r.status === "landed") return void navigate({ href: blobHref(repo.full_name, rev, target.path) });
      if (r.status === "queued") return void navigate({ href: changeHref(repo.full_name, r.change.number ?? "") });
      setError(
        r.status === "conflict"
          ? `${rev} changed ${r.paths.join(", ")} since you opened it: copy your text, reload, and edit it again.`
          : `It can't land on ${rev}: ${r.blockers.map((b) => blockerCopy(b).title).join(", ") || r.error}. Propose it as a pull request instead.`,
      );
    } catch (e) {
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
            autoFocus
            className={`${input} w-64 font-mono`}
          />
        ) : (
          <span className="text-fg">{name}</span>
        )}
        <span className="ml-2 font-sans text-[12px] text-subtle">in {rev}</span>
      </div>
      {created && fileName && "why" in target && <p className="text-[12px] text-danger">{target.why}</p>}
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
      <p className="text-[11.5px] text-subtle">Tab indents; Esc, then Tab, leaves the editor.</p>
      <section className={`${panel} space-y-3 p-5`}>
        <h2 className="text-[14px] font-semibold tracking-[-0.015em]">{how === "direct" ? "Commit changes" : "Propose changes"}</h2>
        <input value={title} onChange={(e) => setTitle(e.target.value)} placeholder={"path" in target ? commitTitle(target.path, created) : "Commit message"} aria-label="Commit message" className={`${input} w-full`} />
        <textarea value={body} onChange={(e) => setBody(e.target.value)} placeholder="An extended description (optional)" aria-label="Extended description" rows={3} className={`${input} w-full resize-y`} />
        <fieldset className="space-y-1.5 text-[13px]">
          <legend className="sr-only">Where it goes</legend>
          <label className={`flex items-start gap-2 ${branch ? "cursor-pointer" : "text-subtle"}`}>
            <input type="radio" name="how" checked={how === "direct"} disabled={!branch} onChange={() => setHow("direct")} className="mt-1 accent-[var(--accent)]" />
            <span>
              Commit directly to <span className="font-mono text-[12px]">{rev}</span>
              {branch === false && <span className="block text-[12px]">Not a branch: propose it instead.</span>}
            </span>
          </label>
          <label className="flex cursor-pointer items-start gap-2">
            <input type="radio" name="how" checked={how === "change"} onChange={() => setHow("change")} className="mt-1 accent-[var(--accent)]" />
            <span>Open a pull request with it</span>
          </label>
        </fieldset>
        <div className="flex items-center gap-2 pt-1">
          <button type="button" onClick={submit} disabled={!changed || busy || branch === null} className={primary}>
            {busy ? "Saving…" : how === "direct" ? "Commit changes" : "Propose changes"}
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
