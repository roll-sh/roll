import { createFileRoute } from "@tanstack/react-router";
import { fetchShare, shareCard, type ShareCard } from "@/lib/agents-server";
import { cardFor, type Card } from "@/lib/og-card";

const DOT: Record<ShareCard["marks"][number], string> = { text: "#3b3b3b", tool: "#6f6f6f", ask: "#a1a1a1", agent: "#d4d4d4" };
const OS: Record<string, string> = { macos: "macOS", linux: "Linux", windows: "Windows" };

/** The link preview: Horizon, the thread's title, who ran it where, and a dot per step. */
function card(c: ShareCard | null): Card {
  const line = c
    ? [c.owner, `${c.machine}${c.os ? ` (${OS[c.os] ?? c.os})` : ""}`, [c.providers.join(" + "), c.model].filter(Boolean).join(" · "), `${c.runs} run${c.runs === 1 ? "" : "s"}`, `${c.steps} step${c.steps === 1 ? "" : "s"}`]
        .filter(Boolean)
        .join("  ·  ")
    : "roll agents";
  return { kicker: "agents · shared thread", title: c?.title ?? "A shared thread", line, dots: (c?.marks ?? []).map((m) => DOT[m]) };
}

/** `og:image` of a share page. An unknown share still gets a generic card, as a crawler may ask late. */
export const Route = createFileRoute("/agents/s/$id/opengraph-image")({
  server: {
    handlers: {
      GET: async ({ request, params: { id } }) => {
        const share = await fetchShare(id).catch(() => null);
        // Revalidated on every use: a revoked share's card goes generic at once.
        return cardFor(request, card(share && shareCard(share)));
      },
    },
  },
});
