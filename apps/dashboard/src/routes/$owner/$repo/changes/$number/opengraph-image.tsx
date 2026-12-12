import { createFileRoute } from "@tanstack/react-router";
import { cardFor } from "@/lib/og-card";

/** A public pull request's link preview (`og:image`); anything else, a generic card. */
export const Route = createFileRoute("/$owner/$repo/changes/$number/opengraph-image")({
  server: {
    handlers: {
      GET: async ({ request, params: { owner, repo, number } }) => {
        const { changeCard } = await import("@/lib/code-cards");
        return cardFor(request, await changeCard(`${owner}/${repo}`, Number(number)));
      },
    },
  },
});
