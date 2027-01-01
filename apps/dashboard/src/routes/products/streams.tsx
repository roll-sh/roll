import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { StreamsPage } from "@/components/marketing/plain/streams/page";
import { productRoute } from "@/lib/product-route";

/** Built from the plain pages' kit (`marketing/plain/kit.tsx`), with scenes of its own. */
export const Route = createFileRoute("/products/streams")({
  ...productRoute("streams"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><StreamsPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
