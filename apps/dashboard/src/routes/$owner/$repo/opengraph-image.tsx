import { createFileRoute } from "@tanstack/react-router";
import { cardFor } from "@/lib/og-card";

/** A public repo's link preview (`og:image`); anything else, a generic card. */
export const Route = createFileRoute("/$owner/$repo/opengraph-image")({
  server: {
    handlers: {
      GET: async ({ request, params: { owner, repo } }) => {
        const { repoCard } = await import("@/lib/code-cards");
        return cardFor(request, await repoCard(`${owner}/${repo}`));
      },
    },
  },
});
