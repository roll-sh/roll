import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { CodePage } from "@/components/marketing/code-page/page";
import { productRoute } from "@/lib/product-route";

/** roll code has a page of its own (docs/marketing.md, "The code page"). */
export const Route = createFileRoute("/products/code")({
  ...productRoute("code"),
  component: CodeProductPage,
});

function CodeProductPage() {
  return (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <CodePage />
      </main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
