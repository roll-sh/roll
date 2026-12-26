import { Check as Tick, ChevronRight, CircleAlert, FileQuestion } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { blobHref } from "@/components/repo/paths";
import { codeApi, type Receipt, type Run, type RunFiles } from "@/lib/code-api";
import { Collapse } from "../agents/animated-height";

/**
 * What was checked on a change and what wasn't (docs/code/proofs.md): the part of the change page
 * that says which changed files no check used, and which check used each of the others. It claims
 * only what roll knows: while a check's files weren't followed, it says so instead.
 */

const count = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;

export function More({ label, children }: { label: string; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <div>
      <button type="button" onClick={() => setOpen(!open)} aria-expanded={open} className="flex items-center gap-1 text-[11.5px] text-muted hover:text-fg">
        <ChevronRight className={`size-3.5 transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} strokeWidth={1.5} />
        {label}
      </button>
      <Collapse open={open}>{children}</Collapse>
    </div>
  );
}

/** Up to `shown` paths, then the rest on request. */
function Paths({ paths, href, shown = 5 }: { paths: string[]; href?: (p: string) => string; shown?: number }) {
  const [all, setAll] = useState(false);
  // Past this many a page of names helps nobody: the API has them all.
  const list = paths.slice(0, all ? 500 : shown);
  const rest = paths.length - list.length;
  return (
    <ul className="space-y-0.5 font-mono text-[11.5px]">
      {list.map((p) => (
        <li key={p} className="truncate" title={p}>
          {href ? (
            <Link href={href(p)} className="text-muted hover:text-fg">
              {p || "(the root)"}
            </Link>
          ) : (
            <span className="text-muted">{p || "(the root)"}</span>
          )}
        </li>
      ))}
      {rest > 0 && (
        <li className="font-sans">
          {all ? (
            <span className="text-subtle">and {rest.toLocaleString("en-US")} more</span>
          ) : (
            <button type="button" onClick={() => setAll(true)} className="text-subtle hover:text-fg">
              Show {rest.toLocaleString("en-US")} more
            </button>
          )}
        </li>
      )}
    </ul>
  );
}

export function ReceiptNotes({ receipt }: { receipt: Receipt }) {
  const files = receipt.files ?? [];
  const unchecked = files.filter((f) => f.state === "unchecked").map((f) => f.path);
  const checked = files.filter((f) => f.state === "checked");
  const { audits } = receipt;
  if (!receipt.settled || receipt.checks.length === 0) return null;
  const known = receipt.unknown.length === 0 && receipt.files !== null;
  return (
    <section aria-label="What was checked" className="mt-3 space-y-2.5 border-t border-line pt-3">
      {receipt.unchecked > 0 ? (
        <div className="flex gap-2.5">
          <FileQuestion className="mt-0.5 size-3.5 shrink-0 text-muted" strokeWidth={1.5} />
          <div className="min-w-0 flex-1 space-y-1">
            <p className="text-[12px]">
              {receipt.unchecked === 1 ? "1 changed file wasn't checked" : `${receipt.unchecked.toLocaleString("en-US")} changed files weren't checked`}
              <span className="text-subtle">: no check looks at {receipt.unchecked === 1 ? "it" : "them"}</span>
            </p>
            <Paths paths={unchecked} href={(p) => blobHref(receipt.repo, receipt.head, p)} />
          </div>
        </div>
      ) : known && checked.length > 0 ? (
        <p className="flex items-center gap-2.5 text-[12px]">
          <Tick className="size-3.5 shrink-0 text-ok" strokeWidth={1.5} /> Checks looked at every code file this changes
        </p>
      ) : null}
      {!known && (
        <div className="space-y-0.5 text-[11.5px] text-subtle">
          <p>
            {receipt.files === null
              ? "roll can't list everything this changes, so it can't say what wasn't checked."
              : "roll can't say which changed files weren't checked:"}
          </p>
          {receipt.unknown.map((u) => (
            <p key={u.check} className="pl-3">
              <span className="font-mono">{u.check}</span>: {u.why}
            </p>
          ))}
        </div>
      )}
      {checked.length > 0 && (
        <More label={`Which check used which file (${checked.length.toLocaleString("en-US")})`}>
          <ul className="max-h-64 space-y-0.5 overflow-auto pt-1.5 pl-[18px] text-[11.5px]">
            {checked.map((f) => (
              <li key={f.path} className="flex gap-3">
                <span className="min-w-0 flex-1 truncate font-mono text-muted" title={f.path}>
                  {f.path}
                </span>
                <span className="shrink-0 text-subtle">{f.checked_by.join(", ")}</span>
              </li>
            ))}
          </ul>
        </More>
      )}
      {audits.checked > 0 && (
        <p className="text-[11.5px] text-subtle">
          roll runs 1 in {audits.one_in} still-valid checks anyway, at its own cost, to test its answer: wrong {count(audits.wrong, "time")} in {audits.checked.toLocaleString("en-US")} here.
        </p>
      )}
    </section>
  );
}

/** Its preview against the default branch's: what running it showed, whether or not a check ran. */
export function PreviewNotes({ receipt }: { receipt: Receipt }) {
  const p = receipt.preview;
  if (!p) return null;
  const differs = p.replay?.differs ?? 0;
  // Whoever can't write to a public repo reads how many, not which.
  const errors = p.errors.filter((e) => e.title);
  const listed = errors.length + p.slower_routes.length + (p.replay?.differ.length ?? 0) > 0;
  const worse = p.new_errors > 0 || p.slower_routes.length > 0 || differs > 0;
  const found = [p.new_errors > 0 && count(p.new_errors, "new error"), p.slower_routes.length > 0 && count(p.slower_routes.length, "slower route"), differs > 0 && count(differs, "different answer")].filter(Boolean);
  return (
    <section aria-label="Its preview" className="mt-3 flex gap-2.5 border-t border-line pt-3 text-[12px]">
      {worse ? <CircleAlert className="mt-0.5 size-3.5 shrink-0 text-danger" strokeWidth={1.5} /> : <Tick className="mt-0.5 size-3.5 shrink-0 text-ok" strokeWidth={1.5} />}
      <div className="min-w-0 flex-1 space-y-1">
        <p>
          {worse ? `${new Intl.ListFormat("en").format(found as string[])} in its preview` : "No new errors and no slower routes in its preview"}
          <span className="text-subtle">, compared with {p.against}&apos;s</span>
        </p>
        {p.replay && (
          <p className="text-[11.5px] text-subtle">
            roll asked both for the same {count(p.replay.asked, "request")}
            {differs === 0 && ": the answers match"}
          </p>
        )}
        {listed && (
          <ul className="space-y-0.5 text-[11.5px] text-muted">
            {errors.map((e) => (
              <li key={`${e.service} ${e.title}`} className="truncate" title={e.title}>
                <span className="text-subtle">{e.service}:</span> <span className="font-mono">{e.title}</span>
              </li>
            ))}
            {p.slower_routes.map((r) => (
              <li key={r.name} className="truncate" title={r.name}>
                <span className="font-mono">{r.name}</span> {r.p50_ms.toLocaleString("en-US")} ms, was {r.main_p50_ms.toLocaleString("en-US")} ms
              </li>
            ))}
            {p.replay?.differ.map((q) => (
              <li key={`${q.service} ${q.method} ${q.path}`} className="truncate" title={`${q.method} ${q.path}`}>
                <span className="font-mono">
                  {q.method} {q.path}
                </span>{" "}
                {q.status !== q.main_status ? `answers ${q.status || "nothing"}, was ${q.main_status || "nothing"}` : `no longer has ${(q.removed ?? []).join(", ")}`}
              </li>
            ))}
          </ul>
        )}
      </div>
    </section>
  );
}

/** What a run used of its tree, on its own page. */
export function RunFilesCard({ run }: { run: Run }) {
  const [files, setFiles] = useState<RunFiles | null>(null);
  useEffect(() => {
    if (run.status !== "success") return;
    let alive = true;
    codeApi.runFiles(run.repo, run.number).then(
      (f) => alive && setFiles(f),
      () => {},
    );
    return () => {
      alive = false;
    };
  }, [run.repo, run.number, run.status]);
  if (!files?.known) return null;
  const href = (p: string) => blobHref(run.repo, run.changeset, p);
  const groups: [string, string[] | null, boolean][] = [
    ["Read", files.read, true],
    ["Looked at", files.looked, true],
    ["Directories listed", files.listed, false],
    ["Looked for, not there", files.absent, false],
    ["Network", files.network, false],
  ];
  return (
    <section className="rounded-xl border border-line bg-panel px-4 py-3">
      <h2 className="mb-1 text-[13px] font-medium">Files it used</h2>
      <p className="mb-2 text-muted">
        {files.always_runs ? `This pass can't stand for a later change: ${files.always_runs}.` : "This pass holds until one of these changes."}
      </p>
      <div className="space-y-1.5">
        {groups.map(
          ([label, paths, link]) =>
            !!paths?.length && (
              <More key={label} label={`${label} (${paths.length.toLocaleString("en-US")})`}>
                <div className="max-h-72 overflow-auto pt-1 pl-[18px]">
                  <Paths paths={paths} href={link ? href : undefined} shown={50} />
                </div>
              </More>
            ),
        )}
      </div>
    </section>
  );
}
