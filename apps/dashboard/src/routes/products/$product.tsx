import { createFileRoute, notFound } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { ProductConnect, ProductDashboard, ProductDemo, ProductFacts, ProductFeatures, ProductHero, ProductRelated, ProductStart } from "@/components/marketing/product-page";
import { pageHead } from "@/lib/head";
import { productBySlug } from "@/lib/marketing";
import { ownStars } from "@/lib/own-stars";

export const Route = createFileRoute("/products/$product")({
  // The products' copy loads with the page, not in the entry every dashboard page downloads.
  loader: async ({ params }) => {
    const p = (await import("@/lib/marketing")).productBySlug(params.product);
    if (!p) throw notFound();
    return { slug: p.slug, title: p.name, description: `${p.tagline} ${p.blurb}`, stars: await ownStars() };
  },
  head: ({ loaderData }) => (loaderData ? pageHead({ title: loaderData.title, description: loaderData.description }) : {}),
  component: ProductPage,
});

function ProductPage() {
  const { slug, stars } = Route.useLoaderData();
  const p = productBySlug(slug)!;
  return (
    <>
      <MarketingHeader stars={stars} />
      <main className="flex-1">
        <ProductHero p={p} />
        <ProductFacts p={p} />
        <ProductConnect p={p} />
        <ProductDashboard p={p} />
        <ProductDemo p={p} />
        <ProductFeatures p={p} />
        <ProductStart p={p} />
        <ProductRelated p={p} />
      </main>
      <MarketingFooter />
    </>
  );
}
