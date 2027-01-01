import { existsSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "vitest";
import { PRODUCTS, productHref } from "./marketing";
import { llms, SITE_PAGES, sitemap, siteHead } from "./site-pages";

const PUBLIC = join(__dirname, "..", "..", "public");

test("every public page has a title and a description a search result shows whole, and its picture", () => {
  for (const p of PRODUCTS) expect(SITE_PAGES).toHaveProperty([productHref(p.slug)]);
  for (const [path, { title, description, picture }] of Object.entries(SITE_PAGES)) {
    expect(`${title} · roll`.length, path).toBeLessThanOrEqual(60);
    expect(description.length, path).toBeLessThanOrEqual(175);
    expect(existsSync(join(PUBLIC, "opengraph-image", `${picture}.png`)), path).toBe(true);
  }
  for (const key of ["title", "description"] as const) expect(new Set(Object.values(SITE_PAGES).map((p) => p[key])).size).toBe(Object.keys(SITE_PAGES).length);
  const home = siteHead("/");
  expect(home.links).toEqual([{ rel: "canonical", href: "https://roll.sh/" }]);
  expect(home.meta).toContainEqual({ property: "og:image", content: "https://roll.sh/opengraph-image/home.png" });
  expect(home.meta).toContainEqual({ name: "twitter:card", content: "summary_large_image" });
});

// Changed what one of them says? `pnpm vitest run src/lib/site-pages.test.ts -u` writes both files again.
test("the sitemap and llms.txt say what the pages say", async () => {
  await expect(sitemap()).toMatchFileSnapshot(join(PUBLIC, "sitemap.xml"));
  await expect(llms()).toMatchFileSnapshot(join(PUBLIC, "llms.txt"));
  expect(readdirSync(PUBLIC)).toContain("robots.txt");
});
