import type { siteHead } from "../site-pages";
import type { ToolSlug } from "./tools";

/**
 * What a tool's route has beside its page: its head, and `now`, the moment the server drew the page at, so the
 * browser starts from the same one. Every page downloads this file: nothing of a tool is imported here but when its page is opened.
 */
export const toolRoute = (slug: ToolSlug) => ({
  loader: async () => (await import("./head")).toolHead(slug),
  head: ({ loaderData }: { loaderData?: { head: ReturnType<typeof siteHead> } }) => loaderData?.head ?? {},
});
