import { useEffect, useState } from "react";
import { isPicture, readPicture } from "@/lib/comment-pictures";

/**
 * A picture in a comment: one of roll's own (`lib/comment-pictures.ts`), loaded as an image, and
 * when the browser can't (a private repo's, read by a token the `<img>` doesn't carry) read again
 * with the viewer's credentials. Any other URL stays a link: a comment never makes its readers'
 * browsers ask someone else's server for anything.
 */
export function CommentImage({ src, alt, inLink = false }: { src: string; alt: string; /** Inside a link already (`[![…](…)](…)`): no link of its own. */ inLink?: boolean }) {
  const [blob, setBlob] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => () => void (blob && URL.revokeObjectURL(blob)), [blob]);
  if (!isPicture(src) || failed) {
    if (inLink) return <>{alt || src}</>;
    return (
      <a href={src} target="_blank" rel="noreferrer nofollow">
        {alt || src}
      </a>
    );
  }
  const shown = blob ?? src;
  const img = (
      <img
        src={shown}
        alt={alt}
        loading="lazy"
        className="max-h-[480px] max-w-full rounded-md border border-line"
        onError={() => {
          if (blob) return setFailed(true);
          readPicture(src).then(setBlob, () => setFailed(true));
        }}
      />
  );
  if (inLink) return img;
  return (
    <a href={src} target="_blank" rel="noreferrer" className="inline-block max-w-full align-top">
      {img}
    </a>
  );
}
