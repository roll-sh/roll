import { FileArchive, FileDown, History, ListTree, Search } from "lucide-react";
import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { useNavigate } from "@tanstack/react-router";
import { Link } from "@/components/link";
import { codeApi, type ChangesetSummary, type PathOwners } from "@/lib/code-api";
import { firstLine, shortId } from "@/lib/code-names";
import type { FileSymbol, SymbolKind } from "@/lib/highlight";
import { languageColor } from "@/lib/language-colors";
import { MARKDOWN, type FileData, type TextInfo } from "@/lib/repo-read";
import { formatBytes } from "@/lib/roll-api";
import { ago } from "@/lib/time";
import { useDismiss } from "../menu-keys";
import { btn } from "../ui";
import { Portrait } from "./avatar";
import { CodeLines, TOOL, TOOL_ON, TOOLBAR } from "./code-lines";
import { KeysTarget } from "./finder";
import { blobHref, changesetHref, commitsHref } from "./paths";
import { LastChangeBar, Readme } from "./sections";
import { DownloadLink } from "@/components/code/download-link";
import { EditLink } from "./edit-links";
import { NotebookView } from "./notebook";

const INFO = "mr-auto flex min-w-0 items-center gap-x-2 overflow-hidden pl-1 font-mono text-[11.5px] whitespace-nowrap text-subtle";
/** Languages that are words: their lines wrap unless the viewer says otherwise. */
const WORDS = /^(markdown|mdx|rst|asciidoc|txt|text|plaintext|log)$/;

const Dot = () => <span aria-hidden>·</span>;

/**
 * Who owns the file, by CODEOWNERS on the default branch (GitHub's "Owned by"): read after the page
 * shows, nothing when no rule owns it or there's no CODEOWNERS.
 */
function Owners({ repo, path, off }: { repo: string; path: string; off: string | null }) {
  const [owners, setOwners] = useState<PathOwners | null>(null);
  useEffect(() => {
    let live = true;
    setOwners(null);
    codeApi.codeowners(repo, path).then(
      (o) => live && setOwners(o),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [repo, path]);
  if (!owners?.owners.length || !owners.rule) return null;
  const owner = repo.split("/")[0];
  return (
    <>
      <Dot />
      <span className="truncate font-sans" title={`${owners.file}, line ${owners.rule.line}: ${owners.rule.pattern}`}>
        Owned by{" "}
        {owners.owners.map((o, i) => (
          <Fragment key={`${i}:${o}`}>
            {i > 0 && ", "}
            {ownerLink(owner, o) ? (
              <Link href={ownerLink(owner, o)!} className="hover:text-fg hover:underline">
                {o}
              </Link>
            ) : (
              o
            )}
          </Fragment>
        ))}
        {/* CODEOWNERS is read from the default branch's head: said in words off it. */}
        {off && ` (on ${off})`}
      </span>
    </>
  );
}

/** Where an owner as CODEOWNERS names it lives: `@name`, `@org/team` (the org's page), a bot (`agent:x`); an email has none. */
function ownerLink(repoOwner: string, o: string): string | null {
  const bot = /^agent:([\w.-]+)$/.exec(o);
  if (bot) return `/${encodeURIComponent(repoOwner)}/@${encodeURIComponent(bot[1])}`;
  const at = /^@([\w.-]+)(?:\/[\w.-]+)?$/.exec(o);
  return at ? `/${encodeURIComponent(at[1])}` : null;
}

/** What a text file is, in a line: the language in its own colour, how long and how big. */
function TextFacts({ info, size }: { info: TextInfo; size: number }) {
  return (
    <>
      {info.label && (
        <>
          <span className="flex items-center gap-1.5 text-muted">
            <i aria-hidden className="size-2 shrink-0 rounded-full" style={{ background: languageColor(info.label) }} />
            {info.label}
          </span>
          <Dot />
        </>
      )}
      <span>{info.lines.toLocaleString("en-US")} {info.lines === 1 ? "line" : "lines"}</span>
      <Dot />
      <span>{formatBytes(size)}</span>
      {!info.highlighted && (
        <>
          <Dot />
          <span>too large to highlight</span>
        </>
      )}
    </>
  );
}

/**
 * One file as its page shows it, in the files workspace, under the change that last touched it:
 * code with line numbers (code-lines.tsx) and beside it an outline of what it defines, markdown
 * rendered with a way to its source and an outline of its headings, a picture on a checkerboard
 * with its size, or, for what can't be shown, the way to download it.
 */
export function FileView({
  repo,
  rev,
  path,
  open = false,
  defaultBranch = null,
  data: { changeset, last, now, size, view },
}: {
  repo: string;
  rev: string;
  path: string;
  /** The repo is public: its raw file and download are plain links (`DownloadLink`). */
  open?: boolean;
  /** The repo's default branch: what CODEOWNERS is read at. */
  defaultBranch?: string | null;
  data: FileData;
}) {
  // A link to a line (`#L12`: a search hit, a permalink) of a file shown as a preview (a table, a
  // rendered Markdown file, an SVG picture) is to its text: the Code view has lines. A whole
  // address: a bare `?…` href resolves against the site's root.
  const navigate = useNavigate();
  const preview = view.kind === "table" || view.kind === "markdown" || view.kind === "notebook" || (view.kind === "image" && /\.svg$/i.test(path));
  useEffect(() => {
    if (!preview || !/^#L\d/.test(window.location.hash)) return;
    const q = new URLSearchParams(window.location.search);
    q.set("plain", "1");
    void navigate({ href: `${window.location.pathname}?${q}${window.location.hash}`, replace: true });
  }, [preview, navigate]);
  const permalink = changeset ? blobHref(repo, changeset, path) : null;
  const raw = codeApi.blobUrl(repo, changeset ?? rev, path);
  const [picture, setPicture] = useState<{ w: number; h: number } | null>(null);
  const symbols = view.kind === "code" ? view.outline : null;
  const html = view.kind === "markdown" ? (view.doc?.html ?? null) : null;
  const entries = useOutline(symbols, html);
  const head = (
    <>
      <KeysTarget rev={rev} permalink={permalink} at={changeset} />
      <LastChangeBar repo={repo} rev={rev} path={path} last={last} now={now} flat />
    </>
  );
  const rawLink = (
    <DownloadLink href={raw} open={open} view label="Raw" className={TOOL} title="The file alone, as it is">
      <FileDown className="size-3.5" />
      <span className="max-sm:hidden">Raw</span>
    </DownloadLink>
  );
  // The outline is a pane beside the file where there's room, and a menu in the toolbar where there isn't.
  const outline = entries.length >= 2;
  const frame = (body: ReactNode, style?: CSSProperties) => (
    <div className="flex min-w-0 flex-1" style={style}>
      <div className="flex min-w-0 flex-1 flex-col">
        {head}
        {body}
      </div>
      {outline && <OutlinePane entries={entries} />}
    </div>
  );

  if (view.kind === "image") {
    const kind = path.split(".").pop()?.toUpperCase();
    return frame(
      <>
        <div className={TOOLBAR}>
          {kind === "SVG" && <ViewToggle preview />}
          <div className={INFO}>
            <span className="text-muted">{kind}</span>
            {/* A vector has no size of its own to speak of. */}
            {picture && kind !== "SVG" && (
              <>
                <Dot />
                <span>
                  {picture.w} × {picture.h}
                </span>
              </>
            )}
            <Dot />
            <span>{formatBytes(size)}</span>
          </div>
          {rawLink}
        </div>
        <Picture repo={repo} rev={changeset ?? rev} path={path} raw={raw} onSize={setPicture} />
      </>,
    );
  }

  if (view.kind === "media") {
    return frame(
      <>
        <div className={TOOLBAR}>
          <div className={INFO}>
            <span className="text-muted">{path.split(".").pop()?.toUpperCase()}</span>
            <Dot />
            <span>{formatBytes(size)}</span>
          </div>
          {rawLink}
        </div>
        <Media repo={repo} rev={changeset ?? rev} path={path} raw={raw} media={view.media} size={size} open={open} />
      </>,
    );
  }

  if (view.kind === "binary" || view.kind === "large") {
    const binary = view.kind === "binary";
    return frame(
      <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 py-20 text-center">
        <FileArchive className="size-6 text-subtle" />
        <div>
          <p className="text-[13.5px] font-medium">{binary ? "This is a binary file" : "This file is too large to show"}</p>
          <p className="mt-1 font-mono text-[11.5px] text-subtle">{formatBytes(size)}</p>
        </div>
        <DownloadLink href={raw} open={open} className={btn}>
          <FileDown className="size-3.5" /> Download
        </DownloadLink>
      </div>,
    );
  }

  const facts = <TextFacts info={view.info} size={size} />;
  const menu = outline && <OutlineMenu entries={entries} />;

  if (view.kind === "table") {
    return frame(
      <>
        <div className={TOOLBAR}>
          <ViewToggle preview />
          <div className={INFO}>
            {facts}
            <Owners repo={repo} path={path} off={defaultBranch && rev !== defaultBranch ? defaultBranch : null} />
          </div>
          <EditLink repo={repo} rev={rev} path={path} className={TOOL} />
          <EditLink repo={repo} rev={rev} path={path} mode="delete" className={TOOL} />
          {rawLink}
        </div>
        <DataTable table={view.table} />
      </>,
    );
  }

  if (view.kind === "notebook") {
    return frame(
      <>
        <div className={TOOLBAR}>
          <ViewToggle preview />
          <div className={INFO}>
            {view.notebook.lang && <span className="text-muted">{view.notebook.lang}</span>}
            {view.notebook.lang && <Dot />}
            <span>
              {view.notebook.cells.length.toLocaleString("en-US")} {view.notebook.cells.length === 1 ? "cell" : "cells"}
            </span>
            <Dot />
            <span>{formatBytes(size)}</span>
            <Owners repo={repo} path={path} off={defaultBranch && rev !== defaultBranch ? defaultBranch : null} />
          </div>
          {rawLink}
        </div>
        <NotebookView notebook={view.notebook} tokens={view.tokens} html={view.html} />
      </>,
    );
  }

  if (view.kind === "markdown") {
    return frame(
      <>
        <div className={TOOLBAR}>
          <ViewToggle preview />
          <div className={INFO}>
            {facts}
            <Owners repo={repo} path={path} off={defaultBranch && rev !== defaultBranch ? defaultBranch : null} />
          </div>
          {menu}
          <EditLink repo={repo} rev={rev} path={path} className={TOOL} />
          <EditLink repo={repo} rev={rev} path={path} mode="delete" className={TOOL} />
          {rawLink}
        </div>
        {view.doc ? (
          <div className="mx-auto w-full max-w-[900px] px-0 py-2 sm:px-4 sm:py-4">
            <Readme doc={view.doc} bare />
          </div>
        ) : (
          <p className="px-6 py-16 text-center text-[13px] text-subtle">This file couldn&apos;t be rendered. Its source is under Code.</p>
        )}
      </>,
      { "--markdown-top": "calc(var(--files-top, 5rem) + 3.75rem)" } as CSSProperties,
    );
  }

  return frame(
    <CodeLines
      // One file's selection never carries to the next (the router keeps this page across paths).
      key={`${repo}@${rev}:${path}`}
      tokens={view.tokens}
      text={view.text}
      permalink={permalink}
      lead={(MARKDOWN.test(path) || /\.(csv|tsv|svg|ipynb)$/i.test(path)) && <ViewToggle preview={false} />}
      info={
        <span className="flex items-center gap-x-2 overflow-hidden whitespace-nowrap">
          {facts}
          <Owners repo={repo} path={path} off={defaultBranch && rev !== defaultBranch ? defaultBranch : null} />
        </span>
      }
      blame={{ repo, rev: changeset ?? rev, path }}
      // Names in code only: prose has none to look up.
      symbols={!view.info.lang || WORDS.test(view.info.lang) ? undefined : repo}
      actions={
        <>
          {menu}
          <EditLink repo={repo} rev={rev} path={path} className={TOOL} />
          <EditLink repo={repo} rev={rev} path={path} mode="delete" className={TOOL} />
          {rawLink}
        </>
      }
      prose={!view.info.lang || WORDS.test(view.info.lang)}
    />,
  );
}

const IMAGE_TYPES: Record<string, string> = {
  svg: "image/svg+xml",
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
  avif: "image/avif",
  ico: "image/x-icon",
  bmp: "image/bmp",
};

/**
 * A picture from the repository, on a checkerboard so what's see-through in it shows. It's the
 * API's own address first; where the browser won't load that as a picture (a repo only its
 * readers see, an API on another scheme) it's read as this viewer and shown from memory.
 */
function Picture({ repo, rev, path, raw, onSize }: { repo: string; rev: string; path: string; raw: string; onSize: (size: { w: number; h: number }) => void }) {
  const [src, setSrc] = useState(raw);
  const [failed, setFailed] = useState(false);
  const made = useRef<string | null>(null);
  useEffect(() => {
    setSrc(raw);
    setFailed(false);
    return () => {
      if (made.current) URL.revokeObjectURL(made.current);
      made.current = null;
    };
  }, [raw]);
  const img = useRef<HTMLImageElement>(null);
  const again = async () => {
    if (made.current) return setFailed(true);
    try {
      const blob = await codeApi.blob(repo, rev, path);
      if (!blob) return setFailed(true);
      const type = IMAGE_TYPES[path.split(".").pop()?.toLowerCase() ?? ""] ?? "application/octet-stream";
      made.current = URL.createObjectURL(new Blob([blob.bytes as BlobPart], { type }));
      setSrc(made.current);
    } catch {
      setFailed(true);
    }
  };
  // A picture the server's page already failed to load says so before this is listening.
  useEffect(() => {
    const el = img.current;
    if (el?.complete && el.naturalWidth === 0 && el.src === raw) void again();
    else if (el?.complete && el.naturalWidth) onSize({ w: el.naturalWidth, h: el.naturalHeight });
    // Once per picture: `again` and `onSize` are new on every draw.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [raw]);
  return (
    <div className="checker grid min-h-[min(60vh,32rem)] flex-1 place-items-center p-8">
      {failed ? (
        <p className="text-[13px] text-subtle">This picture couldn&apos;t be shown.</p>
      ) : (
        // User content from the API.
        <img ref={img} src={src} alt={path} onError={again} onLoad={(e) => onSize({ w: e.currentTarget.naturalWidth, h: e.currentTarget.naturalHeight })} className="max-h-[70vh] max-w-full" />
      )}
    </div>
  );
}

const MEDIA_TYPES: Record<string, string> = {
  mp4: "video/mp4",
  m4v: "video/mp4",
  webm: "video/webm",
  mov: "video/quicktime",
  mp3: "audio/mpeg",
  m4a: "audio/mp4",
  ogg: "audio/ogg",
  oga: "audio/ogg",
  wav: "audio/wav",
  flac: "audio/flac",
};

/** A recording the browser can't stream from the API (a private repo's) is read into memory only up to this. */
const MEDIA_IN_MEMORY = 64 * 1024 * 1024;

/**
 * A video or a sound from the repository, played (GitHub's file view): streamed from the API's own
 * address, which serves it inert; where the browser won't load that (a repo only its readers see),
 * read as this viewer and played from memory when it isn't too big, else it says to download it.
 */
function Media({ repo, rev, path, raw, media, size, open }: { repo: string; rev: string; path: string; raw: string; media: "video" | "audio"; size: number; open: boolean }) {
  const [src, setSrc] = useState(raw);
  const [failed, setFailed] = useState(false);
  const made = useRef<string | null>(null);
  useEffect(() => {
    setSrc(raw);
    setFailed(false);
    return () => {
      if (made.current) URL.revokeObjectURL(made.current);
      made.current = null;
    };
  }, [raw]);
  // The file being shown: a read for another (the page moved on) is dropped when it comes back.
  const current = useRef(raw);
  current.current = raw;
  const again = async () => {
    // A public repo's address loads for anyone: what failed is the format, which memory won't fix.
    if (open || made.current || size > MEDIA_IN_MEMORY) return setFailed(true);
    const asked = raw;
    try {
      const blob = await codeApi.blob(repo, rev, path);
      if (current.current !== asked) return;
      if (!blob) return setFailed(true);
      const type = MEDIA_TYPES[path.split(".").pop()?.toLowerCase() ?? ""] ?? "application/octet-stream";
      made.current = URL.createObjectURL(new Blob([blob.bytes as BlobPart], { type }));
      setSrc(made.current);
    } catch {
      if (current.current === asked) setFailed(true);
    }
  };
  // A recording the server's page already failed to load says so before this is listening.
  const el = useRef<HTMLMediaElement | null>(null);
  useEffect(() => {
    if (el.current?.error && el.current.src === raw) void again();
    // Once per recording: `again` is new on every draw.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [raw]);
  return (
    <div className="grid min-h-[min(40vh,20rem)] flex-1 place-items-center p-8">
      {failed ? (
        <p className="text-[13px] text-subtle">This {media === "video" ? "video" : "recording"} can&apos;t be played here. Download it to play it.</p>
      ) : media === "video" ? (
        // User content from the API: no captions to offer.
        <video ref={el as React.RefObject<HTMLVideoElement>} src={src} controls playsInline preload="metadata" onError={again} aria-label={path} className="max-h-[70vh] max-w-full rounded-lg" />
      ) : (
        <audio ref={el as React.RefObject<HTMLAudioElement>} src={src} controls preload="metadata" onError={again} aria-label={path} className="w-full max-w-xl" />
      )}
    </div>
  );
}

/** Preview / Code for markdown files, as links (`?plain=1`). */
/** A CSV or TSV file as a table (GitHub's): its first row the header, each row numbered, as wide as it needs. */
function DataTable({ table }: { table: import("@/lib/csv").Table }) {
  const [head, ...rows] = table.rows;
  if (!head) return <p className="px-6 py-16 text-center text-[13px] text-subtle">This file is empty.</p>;
  const cols = Math.max(head.length, ...rows.map((r) => r.length));
  return (
    <div className="min-w-0">
      <div className="scroll-fade-x overflow-x-auto focus-visible:outline-1 focus-visible:outline-accent/60" tabIndex={0} role="region" aria-label="The file as a table">
        <table className="min-w-full border-collapse text-[12.5px]">
          <thead className="bg-panel-2">
            <tr>
              <th scope="col" className="w-10 border-b border-line px-3 py-1.5 text-right font-mono text-[11px] font-normal text-subtle" aria-label="Row" />
              {Array.from({ length: cols }, (_, i) => (
                <th key={i} scope="col" className="border-b border-l border-line px-3 py-1.5 text-left font-medium whitespace-nowrap">
                  {head[i] ?? ""}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((r, n) => (
              <tr key={n} className="border-b border-line last:border-0 hover:bg-fg/[0.03]">
                <td className="px-3 py-1 text-right font-mono text-[11px] text-subtle tabular-nums select-none">{n + 1}</td>
                {Array.from({ length: cols }, (_, i) => (
                  <td key={i} className="max-w-[28rem] truncate border-l border-line px-3 py-1 whitespace-pre" title={r[i] && r[i].length > 60 ? r[i] : undefined}>
                    {r[i] ?? ""}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {table.truncated && <p className="border-t border-line px-4 py-2 text-[12px] text-subtle">The first 1,000 rows and 50 columns; Code or Raw has the rest.</p>}
    </div>
  );
}

function ViewToggle({ preview }: { preview: boolean }) {
  const cls = (on: boolean) => `rounded-md px-2.5 py-0.5 text-[12px] outline-none transition-colors duration-150 focus-visible:text-fg ${on ? TOOL_ON : "text-muted hover:text-fg"}`;
  return (
    <span className="mr-1.5 flex shrink-0 rounded-lg border border-line p-0.5">
      <Link href="?" className={cls(preview)} aria-current={preview ? "page" : undefined} replace resetScroll={false}>
        Preview
      </Link>
      <Link href="?plain=1" className={cls(!preview)} aria-current={preview ? undefined : "page"} replace resetScroll={false}>
        Code
      </Link>
    </span>
  );
}

// ── outline ──

/** A line of a file's outline: where it goes, and the element it stands for once that's on the page. */
interface Entry {
  key: string;
  label: string;
  depth: number;
  href: string;
  kind: SymbolKind;
  at: () => HTMLElement | null;
}

/**
 * A file's outline: what its code defines (read with the highlighting), or a rendered document's
 * headings (read from its HTML in the browser, by the ids the page gives them).
 */
function useOutline(symbols: FileSymbol[] | null, html: string | null): Entry[] {
  const [headings, setHeadings] = useState<Entry[]>([]);
  useEffect(() => {
    if (!html) return setHeadings([]);
    const doc = new DOMParser().parseFromString(html, "text/html");
    const found = [...doc.querySelectorAll("h1, h2, h3, h4")].flatMap((h) => {
      // The API prefixes the ids it renders; the address carries the heading's own (sections.tsx).
      const id = h.id.replace(/^user-content-/, "");
      const text = h.textContent?.trim() ?? "";
      return id && text ? [{ id, text, level: Number(h.tagName[1]) }] : [];
    });
    const top = Math.min(...found.map((h) => h.level));
    setHeadings(
      found.map((h, i) => ({
        key: `${i}:${h.id}`,
        label: h.text,
        depth: h.level - top,
        href: `#${h.id}`,
        kind: "heading" as const,
        at: () => document.getElementById(`user-content-${h.id}`),
      })),
    );
  }, [html]);
  const defined = useMemo(
    () =>
      (symbols ?? []).map((s, i) => ({
        key: `${i}:${s.line}`,
        label: s.name,
        depth: s.depth,
        href: `#L${s.line}`,
        kind: s.kind,
        at: () => document.getElementById(`L${s.line}`),
      })),
    [symbols],
  );
  return symbols ? defined : headings;
}

/** The entry the window is reading: the last one whose place is at or above the top of the file's view. */
function useReading(entries: Entry[]): string | null {
  const [key, setKey] = useState<string | null>(null);
  useEffect(() => {
    let frame = 0;
    // The entry the address names (a click in the outline, a link to a heading): it's the one
    // being read until the page is scrolled away from where that jump left it, even when the page
    // is too short to bring it up to the reading line.
    let held: { key: string; y: number } | null = null;
    const hold = () => {
      const at = entries.find((e) => e.href === window.location.hash);
      held = at ? { key: at.key, y: NaN } : null;
    };
    const read = () => {
      frame = 0;
      if (held) {
        if (Number.isNaN(held.y)) held.y = window.scrollY;
        if (Math.abs(window.scrollY - held.y) <= 24) return setKey(held.key);
        held = null;
      }
      // Under the bars that stay put, a little into the file; as a scrolled page
      // runs out, the line slides to the window's foot, so the last entries get their turn.
      const left = document.documentElement.scrollHeight - window.innerHeight - window.scrollY;
      const line = window.scrollY > 0 ? Math.max(200, window.innerHeight - left) : 200;
      let lo = 0;
      let hi = entries.length - 1;
      let found = -1;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        const el = entries[mid].at();
        if (el && el.getBoundingClientRect().top <= line) {
          found = mid;
          lo = mid + 1;
        } else hi = mid - 1;
      }
      setKey(found < 0 ? null : entries[found].key);
    };
    const later = () => {
      if (!frame) frame = requestAnimationFrame(read);
    };
    const onHash = () => {
      hold();
      later();
    };
    hold();
    later();
    window.addEventListener("scroll", later, { passive: true });
    window.addEventListener("hashchange", onHash);
    return () => {
      window.removeEventListener("scroll", later);
      window.removeEventListener("hashchange", onHash);
      if (frame) cancelAnimationFrame(frame);
    };
  }, [entries]);
  return key;
}

const GLYPH: Record<SymbolKind, { letter: string; cls: string; name: string }> = {
  function: { letter: "ƒ", cls: "text-fg", name: "Function" },
  method: { letter: "m", cls: "text-muted", name: "Method" },
  type: { letter: "T", cls: "text-(color:--sh-type)", name: "Type" },
  constant: { letter: "c", cls: "text-(color:--sh-value)", name: "Constant" },
  heading: { letter: "#", cls: "text-subtle", name: "Heading" },
};

/** The outline as a list of links: each to its line or heading, the one being read marked. */
function OutlineList({ entries, reading, onPick }: { entries: Entry[]; reading: string | null; onPick?: () => void }) {
  const prose = entries.every((e) => e.kind === "heading");
  return (
    <ul>
      {entries.map((e) => {
        const on = e.key === reading;
        const g = GLYPH[e.kind];
        return (
          <li key={e.key}>
            <a
              href={e.href}
              onClick={onPick}
              title={prose ? e.label : `${g.name} ${e.label}`}
              aria-current={on ? "location" : undefined}
              data-on={on || undefined}
              className={`flex h-7 items-center gap-2 rounded-lg pr-2 text-[12.5px] outline-none transition-colors duration-100 hover:bg-fg/[0.06] hover:text-fg focus-visible:bg-fg/[0.06] focus-visible:text-fg ${
                on ? "bg-fg/[0.08] text-fg" : e.depth === 0 ? "text-fg/85" : "text-muted"
              }`}
              style={{ paddingLeft: 8 + e.depth * 12 }}
            >
              {!prose && (
                <span aria-hidden className={`w-3 shrink-0 text-center font-mono text-[11px] ${g.cls}`}>
                  {g.letter}
                </span>
              )}
              <span className={`truncate ${prose ? "" : "font-mono text-[12px]"}`}>{e.label}</span>
            </a>
          </li>
        );
      })}
    </ul>
  );
}

/** The outline beside the file, where the window is wide: it follows the reading, and a field narrows a long one. */
function OutlinePane({ entries }: { entries: Entry[] }) {
  const reading = useReading(entries);
  const [q, setQ] = useState("");
  const list = useRef<HTMLDivElement>(null);
  const shown = useMemo(() => (q.trim() ? entries.filter((e) => e.label.toLowerCase().includes(q.trim().toLowerCase())) : entries), [entries, q]);
  // The entry being read stays in sight in the pane: the pane's own scroll, never the window's.
  useEffect(() => {
    const box = list.current;
    const el = box?.querySelector<HTMLElement>("[data-on]");
    if (!box || !el) return;
    const top = el.offsetTop;
    if (top < box.scrollTop + 8) box.scrollTop = top - 8;
    else if (top + el.offsetHeight > box.scrollTop + box.clientHeight - 8) box.scrollTop = top + el.offsetHeight - box.clientHeight + 8;
  }, [reading]);
  return (
    <aside aria-label="Outline" className="hidden w-64 shrink-0 border-l border-line min-[1400px]:block">
      <div className="sticky top-[var(--files-top,0px)] flex max-h-[calc(100svh-var(--files-top,0px))] flex-col">
        <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line pr-3 pl-4">
          {entries.length > 12 ? (
            <label className="flex min-w-0 flex-1 items-center gap-2">
              <Search className="size-3.5 shrink-0 text-subtle" />
              <input
                value={q}
                onChange={(e) => setQ(e.target.value)}
                placeholder="Filter the outline"
                aria-label="Filter the outline"
                spellCheck={false}
                autoComplete="off"
                className="h-8 min-w-0 flex-1 bg-transparent text-[12.5px] outline-none placeholder:text-subtle"
              />
            </label>
          ) : (
            <h2 className="flex-1 text-[12.5px] font-medium">Outline</h2>
          )}
          <span className="font-mono text-[11px] text-subtle tabular-nums">{shown.length}</span>
        </div>
        <div ref={list} className="relative min-h-0 flex-1 overflow-y-auto overscroll-contain p-2 [scrollbar-width:thin]">
          {shown.length ? <OutlineList entries={shown} reading={reading} /> : <p className="px-2 py-1.5 text-[12.5px] text-subtle">Nothing by that name.</p>}
        </div>
      </div>
    </aside>
  );
}

/** The outline as a menu in the toolbar, where there's no room for the pane. */
function OutlineMenu({ entries }: { entries: Entry[] }) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useDismiss(open, useCallback(() => setOpen(false), []), root, trigger);
  return (
    <div ref={root} className="relative min-[1400px]:hidden">
      <button ref={trigger} type="button" onClick={() => setOpen(!open)} aria-expanded={open} aria-haspopup="menu" aria-label="Outline" className={`${TOOL} ${open ? TOOL_ON : ""}`}>
        <ListTree className="size-3.5" />
        <span className="max-sm:hidden">Outline</span>
      </button>
      {open && (
        <nav aria-label="Outline" className="pop pop-in absolute top-[calc(100%+6px)] right-0 z-30 max-h-[min(26rem,60vh)] w-72 max-w-[calc(100vw-2rem)] origin-top-right overflow-y-auto overscroll-contain rounded-xl p-1.5 motion-reduce:animate-none">
          <OutlineList entries={entries} reading={null} onPick={() => setOpen(false)} />
        </nav>
      )}
    </div>
  );
}
