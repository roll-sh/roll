import { createFileRoute } from "@tanstack/react-router";
import { useRef } from "react";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { ProductRelated } from "@/components/marketing/product-page";
import { DayHeader, TasksDay } from "@/components/marketing/tasks-day/page";
import { pageHead } from "@/lib/head";
import { productBySlug } from "@/lib/marketing";

/** The tasks page has a page of its own, as the agents page does. */
export const Route = createFileRoute("/products/tasks")({
  loader: async () => {
    const p = (await import("@/lib/marketing")).productBySlug("tasks")!;
    return { title: p.name, description: `${p.tagline} ${p.blurb}` };
  },
  head: ({ loaderData }) => (loaderData ? pageHead(loaderData) : {}),
  component: TasksPage,
});

function TasksPage() {
  const header = useRef<HTMLDivElement>(null);
  return (
    <>
      <DayHeader of={header}>
        <MarketingHeader />
      </DayHeader>
      <main className="flex-1">
        <TasksDay header={header} />
        <ProductRelated p={productBySlug("tasks")!} />
      </main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
