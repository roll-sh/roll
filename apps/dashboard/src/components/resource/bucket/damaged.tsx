import { useEffect, useState } from "react";
import { CircleAlert } from "lucide-react";
import { formatBytes } from "@/lib/roll-api";
import { storageApi, type DamagedFile, type DamagedList } from "@/lib/storage-api";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { asked, useHere, why } from "./data";
import { moment, some, unnamed } from "./files/words";
import "./damaged.css";

/** What roll's own check found: a file whose contents are gone, or aren't as long as they were. */
export const saysDamaged = (n: number, more?: boolean) => `${more ? "More than " : ""}${some(n, "file")} ${n === 1 && !more ? "is" : "are"} missing or damaged`;

/** On the bucket's own page, only when there are any. */
export function Damaged() {
  const { bucket } = useHere();
  const { go } = usePageAddress();
  if (!bucket.damaged) return null;
  return (
    <p className="bk-damaged" role="alert">
      <CircleAlert />
      <span>{saysDamaged(bucket.damaged)}.</span>
      <button type="button" onClick={() => go({ damaged: "1" })}>
        Show {bucket.damaged === 1 ? "it" : "them"}
      </button>
    </p>
  );
}

const where = (f: DamagedFile) => (f.where === "older" ? `version from ${moment(f.modified_at)}` : f.where === "trash" ? "in the trash" : "");
/** Which ones. Their names are asked for when this opens and kept nowhere else. */
export function DamagedBeside({ bucket, close }: { bucket: string; close: () => void }) {
  const [heard, set] = useState<{ value?: DamagedList; error?: unknown }>({});
  const [turn, again] = useState(0);
  useEffect(() => {
    let gone = false;
    set({});
    asked(storageApi.damaged(bucket)).then(
      (value) => gone || set({ value }),
      (error) => gone || set({ error }),
    );
    return () => {
      gone = true;
    };
  }, [bucket, turn]);
  const { value, error } = heard;
  const hidden = value ? value.hidden.objects + value.hidden.prefixes : 0;
  return (
    <Beside title={`Damaged files in ${bucket}`} close={close}>
      <div className="bk-lost">
        {!!error && (
          <p role="status">
            {why(error)}{" "}
            <button type="button" onClick={() => again((n) => n + 1)}>
              Try again
            </button>
          </p>
        )}
        {value && (value.files.length > 0 || hidden > 0) && <p>Opening one fails or gives something else. Upload it again, or bring back an older version.</p>}
        {value && !value.files.length && !hidden && <p>None any more: they were replaced or deleted since the check.</p>}
        {value && value.files.length > 0 && (
          <ul>
            {value.files.map((f) => (
              <li key={[f.where, f.key, f.version_id, f.deleted_at].join("\n")}>
                <strong>{f.key}</strong>
                <span data-is={f.is}>{f.is === "missing" ? "Missing" : "Wrong size"}</span>
                <small>{[formatBytes(f.size), where(f)].filter(Boolean).join(", ")}</small>
              </li>
            ))}
          </ul>
        )}
        {hidden > 0 && <p>{`${unnamed(value!.hidden)} you can't see the ${hidden === 1 ? "name" : "names"} of.`}</p>}
        {value?.more && <p>There are more. These are the first {value.files.length.toLocaleString("en-US")}.</p>}
      </div>
    </Beside>
  );
}
