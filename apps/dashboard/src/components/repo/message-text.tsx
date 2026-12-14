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
 * `#N` in it to that pull request or issue.
 */
export function MessageTitle({ text, repo, href, className }: { text: string; repo: string; href: string; className?: string }) {
  const parts = messageParts(text);
  if (!parts.some((p) => "ref" in p))
    return (
      <Link href={href} className={`block truncate ${className ?? ""}`}>
        {text}
      </Link>
    );
  return (
    <p className={`truncate ${className ?? ""}`}>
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
    </p>
  );
}
