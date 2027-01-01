import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { PostgresPage } from "@/components/marketing/plain/postgres/page";
import { productRoute } from "@/lib/product-route";

/** Built from the plain pages' kit (`marketing/plain/kit.tsx`), with scenes of its own. */
export const Route = createFileRoute("/products/postgres")({
  ...productRoute("postgres"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><PostgresPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
