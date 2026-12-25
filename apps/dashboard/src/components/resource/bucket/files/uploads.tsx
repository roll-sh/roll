import { useEffect, useMemo, useRef } from "react";
import { cancelUpload, clearUploads, retryUpload, useUploads } from "@/lib/upload-queue";
import { formatBytes } from "@/lib/roll-api";
import { nameOf } from "../folder";
import { some } from "./words";

/** This bucket's uploads. They go on when Files is left, and `landed` is told when some have arrived. */
export function useGoing(bucket: string, landed: () => void) {
  const all = useUploads(bucket);
  const done = all.filter((u) => u.state === "done").length;
  const told = useRef(done);
  const tell = useRef(landed);
  tell.current = landed;
  useEffect(() => {
    if (done <= told.current) return void (told.current = done);
    // Many small ones arrive close together.
    const id = setTimeout(() => {
      told.current = done;
      tell.current();
    }, 500);
    return () => clearTimeout(id);
  }, [done]);
  const going = useMemo(() => new Map(all.filter((u) => u.state === "queued" || u.state === "uploading").map((u) => [u.key, u.total ? u.loaded / u.total : 0])), [all]);
  return { all, going };
}

/** How the uploads are doing, while there's something to say about them. */
export function Uploads({ bucket }: { bucket: string }) {
  const all = useUploads(bucket);
  const going = all.filter((u) => u.state === "queued" || u.state === "uploading");
  const failed = all.filter((u) => u.state === "error");
  if (!going.length && !failed.length) return null;
  const add = (of: typeof all, k: "loaded" | "total") => of.reduce((n, u) => n + u[k], 0);
  // What's done already counts too, so it only ever goes up.
  const counted = all.filter((u) => u.state !== "error" && u.state !== "cancelled");
  const [loaded, total] = [add(counted, "loaded"), add(counted, "total")];
  return (
    <div className="bx-tray" role="status">
      {going.length > 0 && (
        <div>
          <span>
            Uploading {going.length === 1 ? nameOf(going[0].key) : some(going.length, "file")}
            <small>
              {formatBytes(loaded)} of {formatBytes(total)}
            </small>
          </span>
          <button className="rp-place" onClick={() => going.forEach((u) => cancelUpload(u.id))}>
            Stop
          </button>
          <i style={{ transform: `scaleX(${total ? loaded / total : 0})` }} />
        </div>
      )}
      {failed.length > 0 && (
        <div data-bad>
          <span>
            {failed.length === 1 ? `${nameOf(failed[0].key)} wasn't uploaded` : `${failed.length} files weren't uploaded`}
            <small>{failed[0].error}</small>
          </span>
          <button className="rp-place" onClick={() => failed.forEach((u) => retryUpload(u.id))}>
            Try again
          </button>
          <button className="rp-place" onClick={() => clearUploads(bucket)}>
            Leave it
          </button>
        </div>
      )}
    </div>
  );
}
