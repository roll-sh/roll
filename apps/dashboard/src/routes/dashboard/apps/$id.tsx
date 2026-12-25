import { createFileRoute, redirect } from "@tanstack/react-router";

/** Where each of its tabs is now. */
const PLACES: Partial<Record<string, string>> = { code: "code", data: "data", deployments: "deployments", domains: "domains", jobs: "jobs", logs: "logs", metrics: "numbers", settings: "settings", shell: "shell", variables: "variables" };
/** A service's address before it was a card's page: mails, chats and bookmarks still have it. */
export const Route = createFileRoute("/dashboard/apps/$id")({
  beforeLoad: async ({ params, search: { env, tab, q, db, table } }) => {
    const place = PLACES[tab ?? ""];
    const inside = { find: place === "logs" ? q : undefined, table: place === "data" && db && table ? `${db}/${table}` : undefined };
    throw redirect({ href: (await import("@/components/resource/address")).openHref(`service:${params.id}`, { env, place, ...inside }), replace: true });
  },
});
