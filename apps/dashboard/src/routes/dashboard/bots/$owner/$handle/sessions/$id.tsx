import { createFileRoute } from "@tanstack/react-router";
import { SessionScreen } from "@/components/bots/session-screen";
import { pageHead } from "@/lib/head";

/** A bot's session full screen: its turns and work log, the plan, a live composer, what it changed (docs/code/bots.md §10.2.6). */
export const Route = createFileRoute("/dashboard/bots/$owner/$handle/sessions/$id")({
  head: ({ params }) => pageHead({ title: `@${params.handle} · session` }),
  component: function SessionRoute() {
    const { owner, handle, id } = Route.useParams();
    return <SessionScreen owner={owner} handle={handle} id={id} />;
  },
});
