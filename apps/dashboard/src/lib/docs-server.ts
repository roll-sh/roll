import { createServerFn } from "@tanstack/react-start";
import { docPage } from "./docs";
import { docHtml, findable } from "./docs-render";
import type { Findable } from "./docs-search";

/** One page's HTML and its headings; nothing for an address that isn't a page. */
export const loadDoc = createServerFn({ method: "GET" })
  .validator((d: { path: string }) => d)
  .handler(({ data: { path } }) => (docPage(path) ? docHtml(path) : null));

let made: Findable[] | undefined;
export const loadFindable = createServerFn({ method: "GET" }).handler(() => (made ??= findable()));
