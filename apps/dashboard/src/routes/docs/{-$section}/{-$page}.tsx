import { createFileRoute } from "@tanstack/react-router";
import { DocsContents } from "@/components/marketing/docs/contents";
import { DocsPage } from "@/components/marketing/docs/page";

// One route for `/docs` and all its pages: every page of roll loads each route's own code.
export const Route = createFileRoute("/docs/{-$section}/{-$page}")({
  loader: async ({ params }) => (await import("@/lib/docs-load")).loadDocs(params.section, params.page),
  head: ({ loaderData }) => loaderData?.head ?? {},
  component: Docs,
});

function Docs() {
  const { path, doc } = Route.useLoaderData();
  return path && doc ? <DocsPage path={path} doc={doc} /> : <DocsContents />;
}
