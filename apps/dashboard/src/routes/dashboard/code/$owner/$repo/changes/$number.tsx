import { createFileRoute } from "@tanstack/react-router";
import { CodeChange } from "@/components/code/changes";
import { codeShell } from "@/lib/code-shell";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/dashboard/code/$owner/$repo/changes/$number")({
  head: ({ params: { owner, repo, number } }) => pageHead({ title: `${number.startsWith("chg_") ? number : `#${number}`} · ${owner}/${repo}` }),
  // The repo frame's first reads (components/code/frame.tsx), on hover and as the navigation starts.
  loader: ({ params }) => codeShell.prefetch("/v1/code", `/v1/code/repos/${encodeURIComponent(params.owner)}/${encodeURIComponent(params.repo)}`),
  component: function CodeChangePage() {
    const { owner, repo, number } = Route.useParams();
    return <CodeChange key={`${owner}/${repo}#${number}`} fullName={`${owner}/${repo}`} id={number} />;
  },
});
