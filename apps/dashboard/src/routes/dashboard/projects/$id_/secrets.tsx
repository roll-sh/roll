import { createFileRoute, redirect } from "@tanstack/react-router";
import { SecretsPage } from "@/components/secrets/secrets-page";
import { pageHead } from "@/lib/head";
import { prefetchVia } from "@/lib/prefetch";

export const Route = createFileRoute("/dashboard/projects/$id_/secrets")({
  head: () => pageHead({ title: "Secrets" }),
  // Its page on the canvas, once that one opens.
  beforeLoad: async ({ params, search }) => {
    const href = (await import("@/components/resource/secrets/old-address")).newAddress(params.id, search);
    if (href) throw redirect({ href, replace: true });
  },
  loader: ({ params }) => prefetchVia(() => import("@/lib/secrets-api"), (m) => m.prefetchSecrets(params.id)),
  component: Page,
});

function Page() {
  const { id } = Route.useParams();
  const search = Route.useSearch();
  return <SecretsPage id={id} search={search} />;
}
