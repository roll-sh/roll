import { createFileRoute } from "@tanstack/react-router";
import { cardResponse } from "@/lib/og-card";

/** A public pull request's link preview (`og:image`); anything else, a generic card. */
export const Route = createFileRoute("/$owner/$repo/changes/$number/opengraph-image")({
  server: {
    handlers: {
      GET: async ({ params: { owner, repo, number } }) => {
        const { changeCard } = await import("@/lib/code-cards");
        return cardResponse(await changeCard(`${owner}/${repo}`, Number(number)));
      },
    },
  },
});
