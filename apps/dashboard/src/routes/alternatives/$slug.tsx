import { createFileRoute, notFound } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { Instead } from "@/components/marketing/compare/instead";

/** What else there is in place of a company, roll one of them: `/alternatives/heroku`. */
export const Route = createFileRoute("/alternatives/$slug")({
  loader: async ({ params }) => {
    const head = (await import("@/lib/compare/head")).compareHead(`/alternatives/${params.slug}`);
    if (!head) throw notFound();
    return head;
  },
  head: ({ loaderData }) => loaderData ?? {},
  component: Page,
});

function Page() {
  const { slug } = Route.useParams();
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><Instead key={slug} slug={slug} /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
