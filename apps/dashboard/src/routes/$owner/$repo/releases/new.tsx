import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { ReleaseForm } from "@/components/code/releases";
import { Link } from "@/components/link";
import { releaseHref, releasesHref } from "@/components/repo/paths";
import { Connecting } from "@/components/ui";
import { codeApi } from "@/lib/code-api";
import { canChange, useViewer } from "@/lib/viewer";

/** A new release, for the repo's writers: a tag (`?tag=` fills it in), where a new one is made, notes. */
export const Route = createFileRoute("/$owner/$repo/releases/new")({
  validateSearch: (s: Record<string, unknown>): { tag?: string } => (typeof s.tag === "string" && s.tag ? { tag: s.tag } : {}),
  head: () => ({ meta: [{ title: "New release · roll" }, { name: "robots", content: "noindex" }] }),
  component: NewRelease,
});

function NewRelease() {
  const { repo } = Route.useRouteContext();
  const { tag } = Route.useSearch();
  const viewer = useViewer();
  const navigate = useNavigate();
  const full = repo.full_name;
  const writer = canChange(viewer, repo);
  // Where a new tag can be made: the branches, the default first.
  const [branches, setBranches] = useState<string[]>([repo.default_branch]);
  useEffect(() => {
    if (!writer) return;
    let live = true;
    codeApi
      .refs(full)
      .then((refs) => {
        const names = refs.map((r) => r.name).filter((n) => !n.startsWith("refs/"));
        if (live) setBranches([repo.default_branch, ...names.filter((n) => n !== repo.default_branch)]);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [writer, full, repo.default_branch]);
  if (viewer.status === "checking" || (viewer.status === "signed_in" && !viewer.info)) return <Connecting shape="lines" rows={6} label="Checking your access…" />;
  if (!writer) {
    return (
      <div className="mx-auto max-w-md py-16 text-center">
        <h2 className="text-[18px] font-semibold tracking-[-0.03em]">Releases are published by the people who write to {repo.name}</h2>
        <p className="mt-2 text-[13.5px] text-muted">{viewer.status === "signed_in" ? "Your account can read this repository but not change it." : "Sign in with an account that can change this repository."}</p>
        {viewer.status !== "signed_in" && (
          <Link href={`/signin?return_to=${encodeURIComponent(`/${full}/releases/new`)}`} className="mt-6 inline-flex h-8 items-center rounded-lg bg-fg px-3 text-[13px] font-medium text-bg transition hover:opacity-85">
            Sign in
          </Link>
        )}
      </div>
    );
  }
  return (
    <div className="mx-auto max-w-3xl space-y-4">
      <h1 className="text-[20px] font-semibold tracking-[-0.04em]">New release</h1>
      <ReleaseForm
        repo={full}
        initialTag={tag}
        branches={branches}
        defaultBranch={repo.default_branch}
        onCancel={() => void navigate({ href: releasesHref(full) })}
        onSaved={(r) => void navigate({ href: releaseHref(full, r.tag) })}
      />
    </div>
  );
}
