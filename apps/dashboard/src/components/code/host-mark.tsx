import { HorizonMark } from "@roll/brand";
import { Cloud, GitBranch, GitMerge, GitPullRequestArrow, Server } from "lucide-react";
import type { HostKind } from "@/lib/code-api";
import { hostName } from "@/lib/hosts";
import { GitHubMark } from "./github-mark";

export { GitHubMark };

/**
 * A host as an icon. No host's logo is drawn here: GitHub keeps the mark it always had, the others
 * are a plain lucide icon, and their name is always said in text beside it.
 */
export function HostIcon({ kind, className = "size-3.5" }: { kind: HostKind | string; className?: string }) {
  const props = { className, strokeWidth: 1.5, "aria-hidden": true } as const;
  switch (kind) {
    case "github":
      return <GitHubMark className={className} />;
    case "gitlab":
      return <GitMerge {...props} />;
    case "bitbucket":
    case "bitbucket-dc":
      return <GitPullRequestArrow {...props} />;
    case "gitea":
      return <Server {...props} />;
    case "azure":
      return <Cloud {...props} />;
    default:
      return <GitBranch {...props} />;
  }
}

/** Where a repository is kept, on the same raised tile as every kind on the canvas: roll's own mark, or its host's icon. */
export function RepoMark({ host, size = 24 }: { host: HostKind | "native" | null; size?: number }) {
  return (
    <span
      className="grid shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight"
      style={{ width: size, height: size }}
      title={host && host !== "native" ? hostName(host) : "roll"}
    >
      {host && host !== "native" ? <HostIcon kind={host} className={size >= 30 ? "size-4" : "size-3.5"} /> : <HorizonMark size={Math.round(size * 0.58)} interactive={false} />}
    </span>
  );
}
