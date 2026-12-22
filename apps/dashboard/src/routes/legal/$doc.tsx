import { createFileRoute, notFound } from "@tanstack/react-router";
import { DataProcessing } from "@/components/legal/data-processing";
import { Privacy } from "@/components/legal/privacy";
import { Terms } from "@/components/legal/terms";
import type { LegalSlug } from "@/lib/company";
import { pageHead } from "@/lib/head";

const PAGES: Record<LegalSlug, () => React.ReactNode> = { terms: Terms, privacy: Privacy, "data-processing": DataProcessing };

export const Route = createFileRoute("/legal/$doc")({
  loader: async ({ params }) => {
    const doc = (await import("@/lib/company")).LEGAL.find((l) => l.slug === params.doc);
    if (!doc) throw notFound();
    return { slug: doc.slug, title: doc.title, description: doc.body };
  },
  head: ({ loaderData }) => (loaderData ? pageHead({ title: loaderData.title, description: loaderData.description }) : {}),
  component: LegalDocument,
});

function LegalDocument() {
  const Page = PAGES[Route.useLoaderData().slug];
  return <Page />;
}
