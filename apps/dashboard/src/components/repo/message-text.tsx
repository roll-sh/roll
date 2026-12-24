import { Link } from "@/components/link";
import { messageParts } from "@/lib/message-links";
import { changeHref } from "./paths";

/** A changeset's message with its web addresses and `#N` references as links. */
export function MessageText({ text, repo }: { text: string; repo: string }) {
  return (
    <>
      {messageParts(text).map((p, i) =>
        "url" in p ? (
          <a key={i} href={p.url} target="_blank" rel="noreferrer nofollow" className="text-accent hover:underline">
            {p.url}
          </a>
        ) : "ref" in p ? (
          <Link key={i} href={changeHref(repo, p.ref)} className="text-accent hover:underline">
            #{p.ref}
          </Link>
        ) : (
          p.text
        ),
      )}
    </>
  );
}

/**
 * A message's first line as a list row's link (GitHub's commit list): its text leads to `href`, each
 * `#N` in it to that pull request or issue. `clamp` lets it run to a second line.
 */
export function MessageTitle({ text, repo, href, title, clamp = false, className }: { text: string; repo: string; href: string; title?: string; clamp?: boolean; className?: string }) {
  const parts = messageParts(text);
  const cut = clamp ? "line-clamp-2" : "block truncate";
  if (!parts.some((p) => "ref" in p))
    return (
      <Link href={href} title={title} className={`${cut} ${className ?? ""}`}>
        {text}
      </Link>
    );
  return (
    // Not a <p>: a row's title, so its links aren't underlined as a sentence's are (globals.css).
    <span title={title} className={`${cut} ${className ?? ""}`}>
      {parts.map((p, i) =>
        "ref" in p ? (
          <Link key={i} href={changeHref(repo, p.ref)} className="text-accent hover:underline">
            #{p.ref}
          </Link>
        ) : (
          <Link key={i} href={href} className="hover:text-accent">
            {"url" in p ? p.url : p.text}
          </Link>
        ),
      )}
    </span>
  );
}
