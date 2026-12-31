import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { AppsPage } from "@/components/marketing/plain/apps/page";
import { productRoute } from "@/lib/product-route";

/** Built from the plain pages' kit (`marketing/plain/kit.tsx`), with scenes of its own. */
export const Route = createFileRoute("/products/apps")({
  ...productRoute("apps"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><AppsPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
