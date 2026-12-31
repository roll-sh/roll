import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { SecretsPage } from "@/components/marketing/secrets-page/page";
import { productRoute } from "@/lib/product-route";

/** The secrets page has a page of its own, as the agents page does; every other product's is `$product.tsx`. */
export const Route = createFileRoute("/products/secrets")({
  ...productRoute("secrets", "A project's keys and environment variables in one place, per environment. You choose who may see them, every look is in the log, and roll run gives them to your app without a file."),
  component: SecretsRoute,
});

function SecretsRoute() {
  return (
    <>
      <MarketingHeader />
      <main>
        <SecretsPage />
      </main>
      <MarketingFooter />
    </>
  );
}
