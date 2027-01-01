import { createFileRoute, notFound } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { Versus } from "@/components/marketing/compare/versus";
import { comparedBy } from "@/lib/compare/pages";

/** roll and one other company: `/compare/roll-vs-heroku`. */
export const Route = createFileRoute("/compare/$pair")({
  loader: async ({ params }) => {
    const head = (await import("@/lib/compare/head")).compareHead(`/compare/${params.pair}`);
    if (!head) throw notFound();
    return head;
  },
  head: ({ loaderData }) => loaderData ?? {},
  component: Page,
});

function Page() {
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><Versus company={comparedBy(Route.useParams().pair)!} /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
