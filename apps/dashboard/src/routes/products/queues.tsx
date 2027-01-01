import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { QueuesPage } from "@/components/marketing/plain/queues/page";
import { productRoute } from "@/lib/product-route";

/** Built from the plain pages' kit (`marketing/plain/kit.tsx`), with scenes of its own. */
export const Route = createFileRoute("/products/queues")({
  ...productRoute("queues"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><QueuesPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
