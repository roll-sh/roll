import { createFileRoute } from "@tanstack/react-router";
import { YourPreviews } from "@/components/workspace/your-previews";
import { pageHead } from "@/lib/head";

/** The previews of the signed-in person's own changes across their projects (docs/previews.md,
 * "Your previews"); `?view=waiting` those with something waiting on them ("Waiting on you"). */
export const Route = createFileRoute("/dashboard/previews/")({
  head: () => pageHead({ title: "Your previews" }),
  component: Page,
});

function Page() {
  const { view } = Route.useSearch() as { view?: string };
  return <YourPreviews waiting={view === "waiting"} />;
}
