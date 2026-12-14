import { createFileRoute } from "@tanstack/react-router";
import { YourPreviews } from "@/components/workspace/your-previews";
import { pageHead } from "@/lib/head";

/** The previews of the signed-in person's own changes across their projects (docs/previews.md,
 * "Your previews"). */
export const Route = createFileRoute("/dashboard/previews/")({
  head: () => pageHead({ title: "Your previews" }),
  component: YourPreviews,
});
