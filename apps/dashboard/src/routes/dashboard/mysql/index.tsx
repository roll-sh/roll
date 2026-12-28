import { createFileRoute, redirect } from "@tanstack/react-router";

/** roll's mails about an account's databases lead here. Home and ⌘K have the list. */
export const Route = createFileRoute("/dashboard/mysql/")({
  beforeLoad: () => {
    throw redirect({ href: "/dashboard", replace: true });
  },
});
