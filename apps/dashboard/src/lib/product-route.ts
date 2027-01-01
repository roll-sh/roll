/**
 * What the route of a public page has beside the page: its head from `lib/site-pages.ts`, which
 * loads with the page and not in the entry every dashboard page downloads.
 */
export const siteRoute = (path: string) => ({
  loader: async () => (await import("./site-pages")).siteHead(path),
  head: ({ loaderData }: { loaderData?: Awaited<ReturnType<typeof import("./site-pages").siteHead>> }) => loaderData ?? {},
});

export const productRoute = (slug: string) => siteRoute(`/products/${slug}`);
