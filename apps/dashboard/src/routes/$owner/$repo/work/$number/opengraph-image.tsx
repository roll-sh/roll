import { createFileRoute } from "@tanstack/react-router";
import { cardResponse } from "@/lib/og-card";

/** A public issue's link preview (`og:image`); anything else, a generic card. */
export const Route = createFileRoute("/$owner/$repo/work/$number/opengraph-image")({
  server: {
    handlers: {
      GET: async ({ params: { owner, repo, number } }) => {
        const { workCard } = await import("@/lib/code-cards");
        return cardResponse(await workCard(`${owner}/${repo}`, Number(number)));
      },
    },
  },
});
