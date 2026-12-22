import { createFileRoute, notFound } from "@tanstack/react-router";
import { Company } from "@/components/legal/company";
import { DataProcessing } from "@/components/legal/data-processing";
import { Privacy } from "@/components/legal/privacy";
import { Terms } from "@/components/legal/terms";
import { pageHead } from "@/lib/head";

const PAGES = { terms: Terms, privacy: Privacy, "data-processing": DataProcessing };

// One route for `/legal` (the company) and its documents: every page loads each route's own code.
export const Route = createFileRoute("/legal/{-$doc}")({
  loader: async ({ params }) => {
    const doc = (await import("@/lib/company")).legalPage(params.doc);
    if (!doc) throw notFound();
    return doc;
  },
  head: ({ loaderData }) => (loaderData ? pageHead(loaderData) : {}),
  component: LegalDocument,
});

function LegalDocument() {
  const { slug } = Route.useLoaderData();
  const Page = slug ? PAGES[slug] : Company;
  return <Page />;
}
