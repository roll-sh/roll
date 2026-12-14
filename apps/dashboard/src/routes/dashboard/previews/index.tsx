import { createFileRoute } from "@tanstack/react-router";
import { YourPreviews } from "@/components/workspace/your-previews";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

/** The previews of the signed-in person's own changes across their projects (docs/previews.md,
 * "Your previews"). */
export const Route = createFileRoute("/dashboard/previews/")({
  head: () => pageHead({ title: "Your previews" }),
  loader: () => {
    prefetch("/v1/previews?by=me");
  },
  component: YourPreviews,
});
