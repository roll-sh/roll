import { useState } from "react";
import type { Page } from "@/lib/tasks-api";
import { usePoll } from "./ui";

const PAGE = 50;
/** The server reads at most this many at once (`limit` is clamped there). */
const MAX = 1000;

/**
 * A list read page by page by its cursor (as Messages reads): the poll re-reads what's loaded so
 * far, up to the server's 1,000; "Load more" asks for the next page after the cursor, so it goes on
 * past 1,000 instead of asking for a bigger page the server won't give. `key`: the filter; a new one
 * starts over.
 */
export function usePaged<T>(read: (q: { limit: number; cursor?: string }) => Promise<Page<T>>, ms: number, key: string) {
  const [limit, setLimit] = useState(PAGE);
  const [more, setMore] = useState<{ key: string; items: T[]; cursor: string | null } | null>(null);
  const [loading, setLoading] = useState(false);
  const list = usePoll(() => read({ limit: Math.min(limit, MAX) }), ms, `${key}|${limit}`);
  const mine = more?.key === key ? more : null;
  const items = mine?.items ?? list.data?.items ?? [];
  const cursor = mine ? mine.cursor : (list.data?.cursor ?? null);
  const loadMore = async () => {
    if (!cursor) return;
    setLoading(true);
    try {
      const page = await read({ cursor, limit: PAGE });
      setMore({ key, items: [...items, ...page.items], cursor: page.cursor });
      setLimit(Math.min(items.length + page.items.length, MAX));
    } finally {
      setLoading(false);
    }
  };
  // Once the poll holds as much as the pages read by hand (below the server's cap), it takes over again.
  if (mine && list.data && list.data.items.length >= mine.items.length) setMore(null);
  return { list, items, cursor, loadMore, loading };
}
