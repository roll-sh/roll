/** A path taken out of an instance comes as a tar. */
const FIELDS = { size: [124, 12], type: [156, 1], link: [157, 100] } as const;
/** What a long name or a time stands in, before the entry it's about. */
const ABOUT = "xgLK";

/** The one file that's in it, or where a link leads. Nothing for a folder, which stays the tar it is. */
export async function onlyFile(tar: Blob): Promise<{ file: Blob } | { link: string } | undefined> {
  for (let at = 0; at + 512 <= tar.size; ) {
    const head = new Uint8Array(await tar.slice(at, at + 512).arrayBuffer());
    const said = (field: keyof typeof FIELDS) => new TextDecoder().decode(head.subarray(FIELDS[field][0], FIELDS[field][0] + FIELDS[field][1])).split("\0")[0];
    const [type, size] = [said("type"), parseInt(said("size"), 8)];
    if (Number.isNaN(size)) return undefined;
    if (type && ABOUT.includes(type)) at += 512 + Math.ceil(size / 512) * 512;
    else if (type === "0" || !type) return { file: tar.slice(at + 512, at + 512 + size) };
    else return type === "2" ? { link: said("link") } : undefined;
  }
  return undefined;
}
