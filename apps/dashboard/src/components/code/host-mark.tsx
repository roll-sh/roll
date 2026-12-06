import { HorizonMark } from "@roll/brand";
import { Cloud, GitBranch, GitMerge, GitPullRequestArrow, Server } from "lucide-react";
import type { HostKind } from "@/lib/code-api";
import { hostName } from "@/lib/hosts";

/** The GitHub mark (lucide has no brand icons), drawn with currentColor at icon size. */
export function GitHubMark({ className = "size-3.5" }: { className?: string }) {
  return (
    <svg viewBox="0 0 16 16" aria-hidden className={className} fill="currentColor">
      <path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27.68 0 1.36.09 2 .27 1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.013 8.013 0 0016 8c0-4.42-3.58-8-8-8z" />
    </svg>
  );
}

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
