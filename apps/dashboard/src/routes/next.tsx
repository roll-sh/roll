import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { NextHome } from "@/components/marketing/home-next/page";
import { Switcher } from "@/components/marketing/home-next/switcher";
import { pageHead } from "@/lib/head";

/** The proposal for the home page, beside today's at `/`. It isn't found by search engines, and goes once one of them is chosen. */
export const Route = createFileRoute("/next")({
  head: () => pageHead({ title: "The home page, a proposal", description: "The proposed home page of roll.", noindex: true }),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><NextHome /></main>
      <MarketingFooter />
      <Switcher on="/next" />
    </>
  ),
});
