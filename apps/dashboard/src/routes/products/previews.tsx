import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { PreviewsPage } from "@/components/marketing/plain/previews/page";
import { pageHead } from "@/lib/head";

/** Built from the plain pages' kit (`marketing/plain/kit.tsx`), with scenes of its own. */
export const Route = createFileRoute("/products/previews")({
  loader: async () => {
    const p = (await import("@/lib/marketing")).productBySlug("previews")!;
    return { title: p.name, description: `${p.tagline} ${p.blurb}` };
  },
  head: ({ loaderData }) => (loaderData ? pageHead(loaderData) : {}),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <PreviewsPage />
      </main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
