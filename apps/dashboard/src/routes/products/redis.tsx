import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { RedisPlug } from "@/components/marketing/plug/page";
import { ProductRelated } from "@/components/marketing/product-page";
import { pageHead } from "@/lib/head";
import { productBySlug } from "@/lib/marketing";

/** The Redis page has a page of its own (docs/marketing.md, "The Redis page"). */
export const Route = createFileRoute("/products/redis")({
  loader: async () => {
    const p = (await import("@/lib/marketing")).productBySlug("redis")!;
    return { title: p.name, description: `${p.tagline} ${p.blurb}` };
  },
  head: ({ loaderData }) => (loaderData ? pageHead(loaderData) : {}),
  component: RedisPage,
});

function RedisPage() {
  return (
    <RedisPlug header={<MarketingHeader />} footer={<MarketingFooter />}>
      <ProductRelated p={productBySlug("redis")!} />
    </RedisPlug>
  );
}
