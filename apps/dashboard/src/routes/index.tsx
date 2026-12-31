import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { Home } from "@/components/marketing/home/page";
import { pageHead } from "@/lib/head";
import { homeOrApp, signedInHint, typedAddress } from "@/lib/public-pages";

export const Route = createFileRoute("/")({
  beforeLoad: () => homeOrApp(signedInHint(), typedAddress()),
  head: () =>
    pageHead({
      description:
        "Give coding agents their own sandboxes and run production apps, databases, streams, and storage on roll’s serverless infrastructure.",
      og: {
        title: "roll · From sandbox to production",
        description: "Coding agents, hosted sandboxes, and the serverless infrastructure to run what you ship.",
        type: "website",
      },
    }),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><Home /></main>
      <MarketingFooter />
    </>
  ),
});
