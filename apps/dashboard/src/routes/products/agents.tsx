import { createFileRoute } from "@tanstack/react-router";
import { AgentsBuilding } from "@/components/marketing/building/page";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { ProductRelated } from "@/components/marketing/product-page";
import { pageHead } from "@/lib/head";
import { productBySlug } from "@/lib/marketing";

/** The agents page has a page of its own; every other product's is `$product.tsx`. */
export const Route = createFileRoute("/products/agents")({
  loader: async () => {
    const p = (await import("@/lib/marketing")).productBySlug("agents")!;
    return { title: p.name, description: `${p.tagline} ${p.blurb}` };
  },
  head: ({ loaderData }) => (loaderData ? pageHead(loaderData) : {}),
  component: AgentsPage,
});

function AgentsPage() {
  return (
    <>
      <MarketingHeader night />
      <main className="flex-1">
        <AgentsBuilding />
        <ProductRelated p={productBySlug("agents")!} />
      </main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
