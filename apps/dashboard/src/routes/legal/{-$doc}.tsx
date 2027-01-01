import { createFileRoute, notFound } from "@tanstack/react-router";
import { Company } from "@/components/legal/company";
import { DataProcessing } from "@/components/legal/data-processing";
import { Privacy } from "@/components/legal/privacy";
import { Terms } from "@/components/legal/terms";

const PAGES = { terms: Terms, privacy: Privacy, "data-processing": DataProcessing };

// One route for `/legal` (the company) and its documents: every page loads each route's own code.
export const Route = createFileRoute("/legal/{-$doc}")({
  loader: async ({ params }) => {
    const [{ legalPage }, { siteHead }] = await Promise.all([import("@/lib/company"), import("@/lib/site-pages")]);
    const doc = legalPage(params.doc);
    if (!doc) throw notFound();
    return { slug: doc.slug, head: siteHead(doc.slug ? `/legal/${doc.slug}` : "/legal") };
  },
  head: ({ loaderData }) => (loaderData?.head ?? {}),
  component: LegalDocument,
});

function LegalDocument() {
  const { slug } = Route.useLoaderData();
  const Page = slug ? PAGES[slug] : Company;
  return <Page />;
}
