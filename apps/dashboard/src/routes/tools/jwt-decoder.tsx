import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { JwtPage } from "@/components/marketing/tools/jwt-page";
import { toolRoute } from "@/lib/tools/route";

export const Route = createFileRoute("/tools/jwt-decoder")({
  ...toolRoute("jwt-decoder"),
  // The example has to hold for the hour around now, so it's signed for each visit.
  loader: async () => {
    const [{ toolHead }, { exampleToken }] = await Promise.all([import("@/lib/tools/head"), import("@/lib/tools/jwt")]);
    const t = await toolHead("jwt-decoder");
    return { ...t, example: await exampleToken(t.now) };
  },
  component: ToolPage,
});

function ToolPage() {
  const { example, now } = Route.useLoaderData();
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><JwtPage example={example} now={now} /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
