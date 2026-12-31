import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { GatewayPage } from "@/components/marketing/plain/gateway/page";
import { productRoute } from "@/lib/product-route";

/** Built from the plain pages' kit (`marketing/plain/kit.tsx`), with scenes of its own. */
export const Route = createFileRoute("/products/gateway")({
  ...productRoute("gateway"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><GatewayPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
