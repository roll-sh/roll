import { createFileRoute } from "@tanstack/react-router";
import { Explore } from "@/components/feed/explore";
import { pageHead } from "@/lib/head";

/** The Explore tab of a person's own Home (docs/code/feed.md): their feed, what's trending and who to follow. */
export const Route = createFileRoute("/dashboard/explore")({
  head: () => pageHead({ title: "Explore" }),
  component: Explore,
});
