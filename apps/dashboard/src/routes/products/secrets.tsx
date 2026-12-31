import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { ProductRelated } from "@/components/marketing/product-page";
import { SecretsPage } from "@/components/marketing/secrets-page/page";
import { pageHead } from "@/lib/head";
import { productBySlug } from "@/lib/marketing";

/** The secrets page has a page of its own, as the agents page does; every other product's is `$product.tsx`. */
export const Route = createFileRoute("/products/secrets")({
  loader: async () => {
    const p = (await import("@/lib/marketing")).productBySlug("secrets")!;
    return { title: p.name, description: "A project's keys and environment variables in one place, per environment. You choose who may see them, every look is in the log, and roll run gives them to your app without a file." };
  },
  head: ({ loaderData }) => (loaderData ? pageHead(loaderData) : {}),
  component: SecretsRoute,
});

function SecretsRoute() {
  return (
    <>
      <MarketingHeader />
      <main>
        <SecretsPage />
        <ProductRelated p={productBySlug("secrets")!} />
      </main>
      <MarketingFooter />
    </>
  );
}
