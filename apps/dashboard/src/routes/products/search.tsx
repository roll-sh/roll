import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { SearchPage } from "@/components/marketing/plain/search/page";
import { productRoute } from "@/lib/product-route";

/** Built from the plain pages' kit (`marketing/plain/kit.tsx`), with scenes of its own. */
export const Route = createFileRoute("/products/search")({
  ...productRoute("search"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><SearchPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
