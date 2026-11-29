import { createFileRoute } from "@tanstack/react-router";
import { CodeOwner } from "@/components/code/owner";
import { codeApi } from "@/lib/code-api";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/dashboard/code/$owner/")({
  head: ({ params }) => pageHead({ title: `${params.owner} · Code` }),
  // The owner page's first reads (components/code/owner.tsx), on hover and as the navigation starts.
  loader: ({ params }) => codeApi.prefetch("/v1/code", `/v1/code/owners/${encodeURIComponent(params.owner)}`),
  component: function CodeOwnerPage() {
    const { owner } = Route.useParams();
    return <CodeOwner key={owner} name={owner} />;
  },
});
