import { createFileRoute } from "@tanstack/react-router";
import { CodeRepo } from "@/components/code/repo";
import { codeShell } from "@/lib/code-shell";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/dashboard/code/$owner/$repo/")({
  head: ({ params }) => pageHead({ title: `${params.owner}/${params.repo}` }),
  // The repo frame's first reads (components/code/frame.tsx), on hover and as the navigation starts.
  loader: ({ params }) => codeShell.prefetch("/v1/code", `/v1/code/repos/${encodeURIComponent(params.owner)}/${encodeURIComponent(params.repo)}`),
  component: function CodeRepoPage() {
    const { owner, repo } = Route.useParams();
    return <CodeRepo key={`${owner}/${repo}`} fullName={`${owner}/${repo}`} />;
  },
});
