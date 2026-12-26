import { Fragment, type ReactNode } from "react";
import { Link } from "@/components/link";
import { parseMarkdown, type Block, type Inline } from "@/lib/markdown";
import { REF } from "@/lib/message-links";
import { CommentImage } from "./comment-image";

/**
 * A review comment's markdown, as React nodes (raw HTML stays text). Uses the README styles at
 * comment size. Works in server and client components.
 */
export function Markdown({ source, className = "", repo }: { source: string; className?: string; /** Links `#N` to the repo's issue or pull request N. */ repo?: string }) {
  if (!source.trim()) return null;
  return <div className={`markdown markdown-sm ${className}`}>{parseMarkdown(source).map(renderer(repo))}</div>;
}

/** The renderer for one document: `repo` turns `#N` in its text into links to that number. */
function renderer(repo?: string) {
  function block(b: Block, i: number): ReactNode {
    switch (b.t) {
      case "p":
        return <p key={i}>{inline(b.c)}</p>;
      case "h": {
        const H = (["h3", "h3", "h4", "h5"] as const)[b.level - 1];
        return <H key={i}>{inline(b.c)}</H>;
      }
      case "code":
        // Diagrams stay source: no mermaid renderer ships with the dashboard.
        return b.lang === "mermaid" ? (
          <figure key={i}>
            <figcaption className="mb-1 text-[10px] tracking-wide text-subtle uppercase">diagram</figcaption>
            <pre>
              <code>{b.v}</code>
            </pre>
          </figure>
        ) : (
          <pre key={i}>
            <code>{b.v}</code>
          </pre>
        );
      case "table":
        return (
          <div key={i} className="overflow-x-auto">
            <table>
              <thead>
                <tr>
                  {b.head.map((c, j) => (
                    <th key={j} style={b.align[j] ? { textAlign: b.align[j]! } : undefined}>
                      {inline(c, false, true)}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {b.rows.map((row, r) => (
                  <tr key={r}>
                    {row.map((c, j) => (
                      <td key={j} style={b.align[j] ? { textAlign: b.align[j]! } : undefined}>
                        {inline(c, false, true)}
                      </td>
                    ))}
                    {row.length < b.head.length && <td colSpan={b.head.length - row.length} />}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        );
      case "details":
        return (
          <details key={i}>
            <summary>{inline(b.summary)}</summary>
            {b.c.map(block)}
          </details>
        );
      case "quote":
        return <blockquote key={i}>{b.c.map(block)}</blockquote>;
      case "list": {
        const L = b.ordered ? "ol" : "ul";
        return (
          <L key={i}>
            {b.items.map((it, j) => (
              <li key={j}>{inline(it)}</li>
            ))}
          </L>
        );
      }
      case "hr":
        return <hr key={i} />;
    }
  }

  function inline(nodes: Inline[], inLink = false, inCell = false): ReactNode {
    return nodes.map((n, i) => {
      switch (n.t) {
        case "text":
          return <Fragment key={i}>{repo && !inLink ? refs(n.v, repo) : n.v}</Fragment>;
        case "code": {
          // Prefer the breaks in a tool name to cutting a word in half. Copy still gets the original text.
          const parts = inCell && n.v.length <= 128 && n.v.includes("_") ? n.v.split(/(?<=_)(?=[a-zA-Z0-9])/) : null;
          return <code key={i}>{parts ? parts.map((part, j) => <Fragment key={j}>{j > 0 && <wbr />}{part}</Fragment>) : n.v}</code>;
        }
        case "strong":
          return <strong key={i}>{inline(n.c, inLink, inCell)}</strong>;
        case "em":
          return <em key={i}>{inline(n.c, inLink, inCell)}</em>;
        case "del":
          return <del key={i}>{inline(n.c, inLink, inCell)}</del>;
        case "link":
          return (
            <a key={i} href={n.href} target={n.href.startsWith("http") ? "_blank" : undefined} rel="noreferrer nofollow">
              {inline(n.c, true, inCell)}
            </a>
          );
        case "img":
          return <CommentImage key={i} src={n.src} alt={n.alt} inLink={inLink} />;
        case "sub":
          return (
            <sub key={i} className="text-[11px] text-subtle">
              {inline(n.c, inLink, inCell)}
            </sub>
          );
        case "br":
          return <br key={i} />;
      }
    });
  }
  return block;
}

/** `#N` in text, not in a word (`a#1`, `C#1` stay text), as a link to the repo's number N: a pull
 *  request's page, which sends an issue's number on to the issue. */
function refs(text: string, repo: string): ReactNode {
  const parts = text.split(REF);
  if (parts.length === 1) return text;
  return parts.map((part, j) =>
    j % 2 ? (
      <Link key={j} href={`/${repo}/changes/${part}`}>
        #{part}
      </Link>
    ) : (
      part
    ),
  );
}
