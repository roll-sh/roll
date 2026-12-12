import { createFileRoute } from "@tanstack/react-router";
import { cardFor } from "@/lib/og-card";

/**
 * A person's or org's link preview (`og:image` of `/{owner}`). It lives under the reserved
 * `opengraph-image` name: `/{owner}/opengraph-image` would hide a repo of that name.
 */
export const Route = createFileRoute("/opengraph-image/$owner")({
  server: {
    handlers: {
      GET: async ({ request, params: { owner } }) => {
        const { ownerCard } = await import("@/lib/code-cards");
        return cardFor(request, await ownerCard(owner));
      },
    },
  },
});
