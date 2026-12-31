import { createFileRoute } from "@tanstack/react-router";
import { AllProductsPage } from "@/components/marketing/all-products/page";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/products/")({
  head: () =>
    pageHead({
      title: "Products",
      description: "Everything roll has: hosting, databases, files, search, git, coding agents, secrets and more. See what each one is for, or say what you need and find it.",
    }),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1">
        <AllProductsPage />
      </main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
