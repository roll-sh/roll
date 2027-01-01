import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { StorageDesk } from "@/components/marketing/storage-page/page";
import { productRoute } from "@/lib/product-route";
import { productBySlug } from "@/lib/marketing";

/** The storage page has a page of its own; the products without one are `$product.tsx`. */
export const Route = createFileRoute("/products/storage")({
  ...productRoute("storage"),
  component: StoragePage,
});

function StoragePage() {
  const p = productBySlug("storage")!;
  return (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <StorageDesk start={p.dashboard ?? "/dashboard"} note={p.status} />
      </main>
      <MarketingFooter />
    </>
  );
}
