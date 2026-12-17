import { createFileRoute } from "@tanstack/react-router";
import { GatewayClaimPage } from "@/components/agents/gateway/claim-page";
import { pageHead } from "@/lib/head";

/** The claim token is in the fragment. Loading this public page never opens the link. */
export const Route = createFileRoute("/agents/connect/$owner")({
  head: () => pageHead({ title: "Get your gateway key", description: "Claim a personal key to use a shared model gateway.", noindex: "nofollow" }),
  component: function Page() {
    const { owner } = Route.useParams();
    return <GatewayClaimPage key={owner} owner={owner} />;
  },
});
