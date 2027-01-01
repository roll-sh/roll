import { createFileRoute } from "@tanstack/react-router";
import { AgentsBuilding } from "@/components/marketing/building/page";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { productRoute } from "@/lib/product-route";

/** The agents page has a page of its own; every other product's is `$product.tsx`. */
export const Route = createFileRoute("/products/agents")({
  ...productRoute("agents"),
  component: AgentsPage,
});

function AgentsPage() {
  return (
    <>
      <MarketingHeader night />
      <main className="flex-1">
        <AgentsBuilding />
      </main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
