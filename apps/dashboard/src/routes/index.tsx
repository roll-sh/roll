import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { Home } from "@/components/marketing/home/page";
import { homeOrApp, signedInHint, typedAddress } from "@/lib/public-pages";
import { siteRoute } from "@/lib/product-route";

export const Route = createFileRoute("/")({
  beforeLoad: () => homeOrApp(signedInHint(), typedAddress()),
  ...siteRoute("/"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><Home /></main>
      <MarketingFooter />
    </>
  ),
});
