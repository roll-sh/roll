import { createFileRoute } from "@tanstack/react-router";
import { ServicePage } from "@/components/apps/service-page";
import { viewFromSearch } from "@/lib/apps-browse";
import { pageHead } from "@/lib/head";

/** How long a navigation waits for the service's name before its tab says "Service". */
const NAME_WAIT_MS = 400;

export const Route = createFileRoute("/dashboard/apps/$id")({
  // The service's name for its tab, read in the browser (rolld answers the signed-in token, never
  // the server) and never holding the navigation long; the page names the tab itself once it
  // reads the service (a first load, which the server rendered).
  loader: async ({ params }) => {
    if (typeof window === "undefined") return { name: null };
    const { appsApi } = await import("@/lib/apps-api");
    const name = appsApi.service(params.id).then(
      (s) => s.name,
      () => null,
    );
    return { name: await Promise.race([name, new Promise<null>((done) => setTimeout(() => done(null), NAME_WAIT_MS))]) };
  },
  head: ({ loaderData }) => pageHead({ title: loaderData?.name ?? "Service" }),
  component: function ServiceRoute() {
    const { id } = Route.useParams();
    const search = Route.useSearch();
    const { env, tab, q, back } = search;
    return <ServicePage key={id} id={id} env={env} tab={tab} logQuery={q} logBack={back} dataView={tab === "data" ? viewFromSearch(search) : null} />;
  },
});
