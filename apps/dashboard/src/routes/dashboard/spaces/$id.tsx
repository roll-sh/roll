import { createFileRoute } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { DeskForm } from "@/components/desks/desk-form";
import { DeskTitle } from "@/components/desks/desk-title";
import { pageHead } from "@/lib/head";

/** What a desk is and what's on it (docs/desks.md); `new` is the one being made, past the last one in the sidebar. */
export const Route = createFileRoute("/dashboard/spaces/$id")({
  head: ({ params }) => pageHead({ title: params.id === "new" ? "New space" : "Space" }),
  component: function DeskRoute() {
    const { id } = Route.useParams();
    return (
      <AppShell key={id} crumb={<DeskTitle id={id} />} crumbOnPhone bleed>
        <DeskForm id={id} />
      </AppShell>
    );
  },
});
