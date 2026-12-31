import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { CodePage } from "@/components/marketing/code-page/page";
import { ProductRelated } from "@/components/marketing/product-page";
import { pageHead } from "@/lib/head";
import { productBySlug } from "@/lib/marketing";

/** roll code has a page of its own (docs/marketing.md, "The code page"). */
export const Route = createFileRoute("/products/code")({
  loader: async () => {
    const p = (await import("@/lib/marketing")).productBySlug("code")!;
    return { title: p.name, description: `${p.tagline} ${p.blurb}` };
  },
  head: ({ loaderData }) => (loaderData ? pageHead(loaderData) : {}),
  component: CodeProductPage,
});

function CodeProductPage() {
  return (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <CodePage />
        <ProductRelated p={productBySlug("code")!} />
      </main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
