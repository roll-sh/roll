import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { RedisPlug } from "@/components/marketing/plug/page";
import { productRoute } from "@/lib/product-route";

/** The Redis page has a page of its own (docs/marketing.md, "The Redis page"). */
export const Route = createFileRoute("/products/redis")({
  ...productRoute("redis"),
  component: RedisPage,
});

function RedisPage() {
  return <RedisPlug header={<MarketingHeader />} footer={<MarketingFooter />} />;
}
