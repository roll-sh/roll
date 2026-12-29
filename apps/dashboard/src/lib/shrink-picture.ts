/** The middle of a picture as a square WebP `data:` URL, `px` wide at the most and no longer than `max`. */
export async function shrink(f: File, px: number, max: number): Promise<string> {
  if (!/^image\/(png|jpeg|webp)$/.test(f.type)) throw new Error("A PNG, JPEG or WebP picture");
  const bitmap = await createImageBitmap(f);
  const side = Math.min(bitmap.width, bitmap.height);
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = Math.min(px, side);
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("This browser can't read the picture");
  // The middle square, scaled down.
  ctx.drawImage(bitmap, (bitmap.width - side) / 2, (bitmap.height - side) / 2, side, side, 0, 0, canvas.width, canvas.height);
  for (const q of [0.9, 0.75, 0.6]) {
    const url = canvas.toDataURL("image/webp", q);
    if (url.startsWith("data:image/webp") && url.length <= max) return url;
  }
  const png = canvas.toDataURL("image/png");
  if (png.length <= max) return png;
  throw new Error("That picture is too big even made small");
}
