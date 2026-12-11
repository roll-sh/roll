import { createFileRoute } from "@tanstack/react-router";
import { CodeInbox } from "@/components/code/inbox";
import { pageHead } from "@/lib/head";

/** A person's inbox: reviews asked of them, mentions, replies and issues given to them (docs/code/http-api.md, "Inbox"). */
export const Route = createFileRoute("/dashboard/inbox")({
  head: () => pageHead({ title: "Inbox" }),
  component: CodeInbox,
});
