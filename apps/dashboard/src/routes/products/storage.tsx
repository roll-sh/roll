import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { ProductRelated } from "@/components/marketing/product-page";
import { StorageDesk } from "@/components/marketing/storage-page/page";
import { pageHead } from "@/lib/head";
import { productBySlug } from "@/lib/marketing";

/** The storage page has a page of its own; the products without one are `$product.tsx`. */
export const Route = createFileRoute("/products/storage")({
  loader: async () => {
    const p = (await import("@/lib/marketing")).productBySlug("storage")!;
    return { title: p.name, description: `${p.tagline} ${p.blurb}` };
  },
  head: ({ loaderData }) => (loaderData ? pageHead(loaderData) : {}),
  component: StoragePage,
});

function StoragePage() {
  const p = productBySlug("storage")!;
  return (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <StorageDesk start={p.dashboard ?? "/dashboard"} />
        <ProductRelated p={p} />
      </main>
      <MarketingFooter />
    </>
  );
}
