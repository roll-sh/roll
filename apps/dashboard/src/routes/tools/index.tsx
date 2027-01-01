import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { ToolsBench } from "@/components/marketing/tools/bench";

/** The free tools (docs/marketing.md, "The free tools"). Their answers come with the page, and their code doesn't. */
export const Route = createFileRoute("/tools/")({
  loader: async () => {
    const [{ siteHead }, { bench }] = await Promise.all([import("@/lib/site-pages"), import("@/lib/tools/bench")]);
    return { head: siteHead("/tools"), bench: await bench(Date.now()) };
  },
  head: ({ loaderData }) => loaderData?.head ?? {},
  component: ToolsPage,
});

function ToolsPage() {
  const { bench } = Route.useLoaderData();
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><ToolsBench of={bench} /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
