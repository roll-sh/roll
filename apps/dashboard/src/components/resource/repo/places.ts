import { Activity, CircleDot, CirclePlay, Code2, ExternalLink, GitBranch, GitCommitHorizontal, GitPullRequest, ListOrdered, Settings2, Tag } from "lucide-react";
import type { Place } from "../page";

/** Those with an `href` are the repository's own pages, which stand in the project's frame when they're opened from it (repo/frame.tsx). */
export const places: readonly Place[] = [
  { id: "overview", name: "Code", icon: Code2, also: "overview files readme about languages" },
  { id: "changes", name: "Pull requests", icon: GitPullRequest, href: (ref) => `/${ref}/changes`, also: "changes reviews" },
  { id: "issues", name: "Issues", icon: CircleDot, href: (ref) => `/${ref}/work`, also: "work milestones" },
  { id: "ci", name: "CI", icon: CirclePlay, href: (ref) => `/${ref}/ci`, also: "checks runs" },
  { id: "activity", name: "Activity", icon: Activity, also: "landed landings timeline apps deployed main green red" },
  { id: "queue", name: "Queue", icon: ListOrdered, some: true, more: true, href: (ref) => `/${ref}/queue`, also: "merge queue landing" },
  { id: "commits", name: "Commits", icon: GitCommitHorizontal, more: true, href: (ref) => `/${ref}/commits`, also: "history log changesets" },
  { id: "branches", name: "Branches", icon: GitBranch, more: true, href: (ref) => `/${ref}/branches`, also: "tags compare" },
  { id: "releases", name: "Releases", icon: Tag, more: true, href: (ref) => `/${ref}/releases`, also: "tags versions downloads" },
  { id: "public", name: "View on roll", icon: ExternalLink, more: true, href: (ref) => `/${ref}`, also: "public page what everybody sees share" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "name visibility landing reviews webhooks collaborators share delete" },
];

/** Which place one of the repository's own pages belongs to, by what stands after its name (`changes/12`, `tree/main/src`). */
const under: Record<string, string> = { changeset: "commits", compare: "branches", changes: "changes", work: "issues", milestones: "issues", ci: "ci", queue: "queue", commits: "commits", branches: "branches", releases: "releases", settings: "settings" };
export const placeAt = (rest: string) => under[rest.split("/")[0]] ?? "overview";
