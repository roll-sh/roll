import { openHref, type Asked } from "../address";

/** Where each tab of the old page went, by its name in the hash. */
const NOW: Record<string, Asked> = {
  branches: { place: "branches" },
  schema: { place: "tables" },
  data: { place: "tables" },
  console: { place: "cql" },
  imports: { place: "imports" },
  activity: { place: "activity" },
};

/** An old link's page now: on its project's canvas, or by itself. */
export const hrefNow = (hash: string, id: string) => openHref("nosql:" + id, NOW[hash.slice(1)]);
