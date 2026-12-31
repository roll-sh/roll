import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { NosqlPage } from "@/components/marketing/plain/nosql/page";
import { productRoute } from "@/lib/product-route";

/** Built from the plain pages' kit (`marketing/plain/kit.tsx`), with scenes of its own. */
export const Route = createFileRoute("/products/nosql")({
  ...productRoute("nosql"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><NosqlPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
