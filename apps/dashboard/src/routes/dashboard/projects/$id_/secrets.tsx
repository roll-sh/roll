import { createFileRoute, redirect } from "@tanstack/react-router";

/** Its address before it was a card's page: mails and chats sent before still have it. */
export const Route = createFileRoute("/dashboard/projects/$id_/secrets")({
  beforeLoad: async ({ params, search }) => {
    throw redirect({ href: (await import("@/components/resource/secrets/old-address")).newAddress(params.id, search), replace: true });
  },
});
