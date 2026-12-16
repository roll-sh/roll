import { CircleCheck, CircleDot } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { workHref } from "@/components/repo/paths";
import { codeApi, type WorkItem } from "@/lib/code-api";

/**
 * A pull request's linked issue as GitHub names one: `#12` and its title, a link to it, done or
 * open by its mark. Read in the browser; until then (or when it can't be read) its id.
 */
export function LinkedIssue({ id, repo }: { id: string; repo: string }) {
  const [item, setItem] = useState<WorkItem | null>(null);
  useEffect(() => {
    let alive = true;
    setItem(null);
    codeApi.workById(id).then(
      (w) => alive && setItem(w),
      () => {},
    );
    return () => {
      alive = false;
    };
  }, [id]);
  if (!item) return <span className="font-mono text-[12px] text-muted">{id}</span>;
  const done = item.state === "done" || item.state === "closed";
  return (
    <Link href={workHref(repo, item.number)} className="inline-flex min-w-0 items-center gap-1.5 text-[12.5px] text-fg hover:text-accent">
      {done ? <CircleCheck className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} /> : <CircleDot className="size-3.5 shrink-0 text-ok" strokeWidth={1.5} />}
      <span className="shrink-0 font-mono text-subtle">#{item.number}</span>
      <span className="truncate">{item.title}</span>
    </Link>
  );
}
