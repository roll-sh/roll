import { pageHead } from "./head";

/**
 * What every product page's route has beside its page: its name and description from
 * `lib/marketing.ts`, which loads with the page and not in the entry every dashboard page downloads.
 */
export const productRoute = (slug: string, description?: string) => ({
  loader: async () => {
    const p = (await import("./marketing")).productBySlug(slug)!;
    return { title: p.name, description: description ?? `${p.tagline} ${p.blurb}` };
  },
  head: ({ loaderData }: { loaderData?: { title: string; description: string } }) => (loaderData ? pageHead(loaderData) : {}),
});
