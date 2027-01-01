import { notFound, redirect } from "@tanstack/react-router";
import { DOCS, docPage } from "./docs";
import { loadDoc } from "./docs-server";
import { siteHead } from "./site-pages";

/** What `/docs`, a section's address and a page's answer: the contents, the section's first page, and the page or a 404. */
export async function loadDocs(section?: string, slug?: string) {
  if (!section) return { head: siteHead("/docs") };
  const first = DOCS.find((s) => s.slug === section)?.pages[0];
  if (!first) throw notFound();
  if (!slug) throw redirect({ href: first.path });
  const path = `/docs/${section}/${slug}`;
  const doc = docPage(path) && (await loadDoc({ data: { path } }));
  if (!doc) throw notFound();
  return { head: siteHead(path), path, doc };
}
