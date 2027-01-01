import { createFileRoute } from "@tanstack/react-router";
import { AllProductsPage } from "@/components/marketing/all-products/page";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { siteRoute } from "@/lib/product-route";

export const Route = createFileRoute("/products/")({
  ...siteRoute("/products"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <AllProductsPage />
      </main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
