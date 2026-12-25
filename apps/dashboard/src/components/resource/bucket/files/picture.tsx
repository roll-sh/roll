import { useEffect, useState } from "react";
import { withSession } from "@/lib/code-token";
import { storageApi } from "@/lib/storage-api";
import { storageHeaders } from "@/lib/storage-session";
import { Sign } from "./look";
import type { Item } from "./shelf";

/** What roll can make a small copy of. */
export const renders = (i: Pick<Item, "dir" | "type">) => !i.dir && /^image\/(jpeg|jpg|png|webp|gif)\b/i.test(i.type ?? "");
/** Only what anyone may open is ever drawn in a list: a private file is opened one at a time, and that's written down. */
export const pictured = (i: Item) => i.open && renders(i);

/** A small copy of a picture, never the original. Read with the page's credentials, which an `<img>` can't send. */
export function usePicture(bucket: string, { path, at }: Pick<Item, "path" | "at">, width: number, version?: string) {
  const [got, set] = useState<{ src?: string; error?: string }>({});
  useEffect(() => {
    const stop = new AbortController();
    let src: string | undefined;
    set({});
    fetch(storageApi.thumbnailUrl(bucket, path, width, version), withSession({ headers: storageHeaders(), signal: stop.signal }))
      .then(async (r) => {
        if (!r.ok) throw new Error(((await r.json().catch(() => ({}))) as { error?: string }).error ?? "The server couldn't draw it");
        const blob = await r.blob();
        if (stop.signal.aborted) return;
        src = URL.createObjectURL(blob);
        set({ src });
      })
      .catch((e: Error) => !stop.signal.aborted && set({ error: e.message }));
    return () => {
      stop.abort();
      if (src) URL.revokeObjectURL(src);
    };
  }, [bucket, path, at, width, version]);
  return got;
}
export function Picture({ bucket, item, width }: { bucket: string; item: Item; width: number }) {
  const { src, error } = usePicture(bucket, item, width);
  if (error) return <Sign of={item} />;
  return src ? <img src={src} alt="" draggable={false} /> : null;
}
