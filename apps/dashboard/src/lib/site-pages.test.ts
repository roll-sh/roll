import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "vitest";
import { PRODUCTS, productHref } from "./marketing";
import { aiCatalog, hasText, llms, SITE_PAGES, sitemap, siteHead, skillsIndex } from "./site-pages";
import { llmsFull, silentPages, textAnswer } from "./site-text";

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
  expect(home.links).toEqual([
    { rel: "canonical", href: "https://roll.sh/" },
    { rel: "alternate", type: "text/markdown", href: "https://roll.sh/index.md" },
  ]);
  expect(home.meta).toContainEqual({ property: "og:image", content: "https://roll.sh/opengraph-image/home.png" });
  expect(home.meta).toContainEqual({ name: "twitter:card", content: "summary_large_image" });
});

// Changed what one of them says, or SKILL.md? `pnpm vitest run src/lib/site-pages.test.ts -u` writes the files again.
test("the sitemap, llms.txt and the files agents look for say what the pages say", async () => {
  await expect(sitemap()).toMatchFileSnapshot(join(PUBLIC, "sitemap.xml"));
  await expect(llms()).toMatchFileSnapshot(join(PUBLIC, "llms.txt"));
  const skill = readFileSync(join(PUBLIC, "SKILL.md"), "utf8");
  await expect(skillsIndex(skill, createHash("sha256").update(skill).digest("hex"))).toMatchFileSnapshot(join(PUBLIC, ".well-known", "agent-skills", "index.json"));
  await expect(aiCatalog()).toMatchFileSnapshot(join(PUBLIC, ".well-known", "ai-catalog.json"));
  expect(readdirSync(PUBLIC)).toContain("robots.txt");
});

test("every page is there as text, by its .md address and for whoever asks for Markdown", async () => {
  expect(silentPages()).toEqual([]);
  const redis = textAnswer("/products/redis.md", null)!;
  expect(redis.headers.get("content-type")).toBe("text/markdown; charset=utf-8");
  expect(redis.headers.get("link")).toBe('<https://roll.sh/products/redis>; rel="canonical"');
  const said = await redis.text();
  expect(said).toContain("# Serverless Redis");
  expect(await textAnswer("/products/redis", "text/markdown, text/html, */*")!.text()).toBe(said);
  expect(await textAnswer("/index.md", null)!.text()).toContain("## Questions");
  const all = await textAnswer("/llms-full.txt", null)!.text();
  expect(all).toBe(llmsFull());
  for (const path of Object.keys(SITE_PAGES).filter(hasText)) expect(all).toContain(`Page: https://roll.sh${path}\n`);
});

test("a browser gets the page, and a repository's own Markdown stays its own", () => {
  expect(textAnswer("/products/redis", "text/html,application/xhtml+xml,*/*;q=0.8")).toBeUndefined();
  expect(textAnswer("/products/redis", "text/html, text/markdown;q=0.5")).toBeUndefined();
  for (const path of ["/acme/shop/blob/main/README.md", "/dashboard", "/legal/terms.md"]) expect(textAnswer(path, "text/markdown")).toBeUndefined();
});
