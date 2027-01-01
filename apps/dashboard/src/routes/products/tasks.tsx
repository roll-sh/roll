import { createFileRoute } from "@tanstack/react-router";
import { useRef } from "react";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { DayHeader, TasksDay } from "@/components/marketing/tasks-day/page";
import { productRoute } from "@/lib/product-route";

/** The tasks page has a page of its own, as the agents page does. */
export const Route = createFileRoute("/products/tasks")({
  ...productRoute("tasks"),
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
      </main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
