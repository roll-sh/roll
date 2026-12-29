import { Link } from "@/components/link";
import type { Signature } from "@/lib/code-api";

/** Who a commit is by: the roll person, a link to their profile, or the name git wrote for anyone else. */
export function Author({ by, className = "" }: { by: Signature; className?: string }) {
  return by.handle ? (
    <Link href={`/${by.handle}`} title={by.name} className={`outline-none hover:underline focus-visible:underline ${className}`}>
      {by.handle}
    </Link>
  ) : (
    <span title={by.name} className={className}>
      {by.name}
    </span>
  );
}
