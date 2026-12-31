import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { PreviewsPage } from "@/components/marketing/plain/previews/page";
import { productRoute } from "@/lib/product-route";

/** Built from the plain pages' kit (`marketing/plain/kit.tsx`), with scenes of its own. */
export const Route = createFileRoute("/products/previews")({
  ...productRoute("previews"),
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
