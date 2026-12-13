import { Link } from "@/components/link";
import { filterQuery } from "@/lib/owner-page";

/** A topic, as a link to the repositories that carry it. Apart from `owner-repos` (the repo page
 *  shows topics, never an owner's list). */
export function Topic({ owner, topic }: { owner: string; topic: string }) {
  return (
    <Link
      href={`/${owner}${filterQuery({ q: topic, language: "", type: "all", sort: "updated" })}`}
      className="inline-flex items-center min-h-6 rounded-full bg-accent/10 px-2.5 py-0.5 text-[12px] font-medium text-accent outline-none transition-colors duration-150 hover:bg-accent/20 focus-visible:ring-2 focus-visible:ring-accent/70"
    >
      {topic}
    </Link>
  );
}
