import { createFileRoute, redirect } from "@tanstack/react-router";

/** A NoSQL database's address before it was a card's page: roll's servers still hand it out. */
export const Route = createFileRoute("/dashboard/nosql/$id")({
  beforeLoad: ({ params }) => {
    throw redirect({ href: `/dashboard/open/nosql/${encodeURIComponent(params.id)}`, replace: true });
  },
});
