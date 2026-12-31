import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { AccessPage } from "@/components/marketing/plain/access/page";
import { productRoute } from "@/lib/product-route";

/** Built from the plain pages' kit (`marketing/plain/kit.tsx`), with scenes of its own. */
export const Route = createFileRoute("/products/access")({
  ...productRoute("access"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <AccessPage />
      </main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
