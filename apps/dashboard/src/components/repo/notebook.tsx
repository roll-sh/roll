import { Markdown } from "@/components/code/markdown";
import type { Token } from "@/lib/highlight";
import type { Notebook } from "@/lib/notebook";

/**
 * A Jupyter notebook as it reads (GitHub's): text cells as markdown, code cells highlighted with
 * their count (`[3]`) and what they printed under them, pictures as pictures. Nothing in it runs:
 * `lib/notebook.ts` keeps only text and checked images; markdown cells come rendered from roll.
 */
export function NotebookView({ notebook, tokens, html }: { notebook: Notebook; tokens: (Token[][] | null)[]; html?: (string | null)[] | null }) {
  if (!notebook.cells.length) return <p className="px-6 py-16 text-center text-[13px] text-subtle">This notebook has no cells.</p>;
  return (
    <div className="mx-auto w-full max-w-[960px] space-y-4 px-3 py-5 sm:px-6">
      {notebook.cells.map((c, i) => (
        <section key={i} className="grid grid-cols-[3.5rem_minmax(0,1fr)] gap-x-2">
          <span aria-hidden className="pt-2 text-right font-mono text-[11px] text-subtle">
            {c.kind === "code" ? `[${c.count ?? " "}]` : ""}
          </span>
          {c.kind === "markdown" && html?.[i] ? (
            // Rendered by roll as a README is (its math, its pictures), sanitized there (docs/code/http-api.md).
            <div className="markdown min-w-0 py-1 text-[14px]" dangerouslySetInnerHTML={{ __html: html[i]! }} />
          ) : c.kind === "markdown" ? (
            // No `repo`: a notebook's "approach #2" isn't pull request 2.
            <Markdown source={c.source} className="min-w-0 py-1 text-[14px]" />
          ) : (
            <div className="min-w-0 space-y-2">
              <pre className="scroll-fade-x overflow-x-auto rounded-lg border border-line bg-panel px-3 py-2 font-mono text-[12.5px] leading-[1.6]">
                <code>
                  {tokens[i]
                    ? tokens[i]!.map((line, n) => (
                        <span key={n}>
                          {line.map((t, k) => (t.c ? <span key={k} className={t.c}>{t.t}</span> : t.t))}
                          {"\n"}
                        </span>
                      ))
                    : c.source}
                </code>
              </pre>
              {c.kind === "code" &&
                c.outputs.map((o, k) =>
                  o.kind === "image" ? (
                    // A picture the notebook holds: a checked base64 image.
                    <img key={k} src={o.src} alt={`Output ${k + 1} of cell ${c.count ?? i + 1}`} className="checker max-w-full rounded-md" />
                  ) : (
                    <pre key={k} className={`scroll-fade-x max-h-96 overflow-auto px-3 font-mono text-[12px] leading-[1.55] whitespace-pre ${o.error ? "text-danger" : "text-muted"}`}>
                      {o.text}
                    </pre>
                  ),
                )}
            </div>
          )}
        </section>
      ))}
      {notebook.truncated && <p className="text-center text-[12px] text-subtle">Only its first {notebook.cells.length.toLocaleString("en-US")} cells are shown: Raw has the rest.</p>}
    </div>
  );
}
