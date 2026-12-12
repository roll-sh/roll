import { createFileRoute } from "@tanstack/react-router";
import { cardFor } from "@/lib/og-card";

/** A public issue's link preview (`og:image`); anything else, a generic card. */
export const Route = createFileRoute("/$owner/$repo/work/$number/opengraph-image")({
  server: {
    handlers: {
      GET: async ({ request, params: { owner, repo, number } }) => {
        const { workCard } = await import("@/lib/code-cards");
        return cardFor(request, await workCard(`${owner}/${repo}`, Number(number)));
      },
    },
  },
});
