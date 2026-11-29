import { createFileRoute } from "@tanstack/react-router";
import { ChatLink } from "@/components/chat-link";
import { pageHead } from "@/lib/head";

/** The signed-in person's chat identities; `?code=` (the link roll gave them in chat) comes first. */
export const Route = createFileRoute("/dashboard/chat-link")({
  head: () => pageHead({ title: "Chat identities" }),
  component: function ChatLinkRoute() {
    const { code } = Route.useSearch() as { code?: string };
    return <ChatLink code={typeof code === "string" ? code : undefined} />;
  },
});
