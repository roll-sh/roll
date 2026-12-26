import { useRef, useState } from "react";
import { Copy, ListTree, Minus, Pencil, Plus, Trash2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { copyOrSay } from "@/lib/notice";
import { esJson, esRaw, indexPath } from "@/lib/search-api";
import { deleteRequest, formatJson, hitSources, idProblem, sourceCells, writeRequest } from "@/lib/search-docs";
import { Beside } from "../beside";
import { Changed } from "./conflict";
import { useSearch, why } from "./data";
import { DocumentEditor } from "./document-editor";
import { read as readable } from "./documents";
import type { Hit } from "./documents-view";
import { Json } from "./index-made";
import { Long } from "./long";
import type { Keep, Typed } from "./unsaved";

/** One document with every value whole, and what can be done with it. */
export function One({ hit: listed, typed, keep, saved, close, around, narrow }: { hit: Hit; /** What somebody typed in it and hasn't saved. */ typed?: Typed; keep: Keep; saved: () => void; close: () => void; /** Shows what came just before and after it. */ around?: () => void; /** How to look for a value, or for everything but it, where that can be done. */ narrow?: (name: string, value: string) => ((not: boolean) => void) | undefined }) {
  const { cluster: c, can } = useSearch();
  /** What somebody is changing, as it was when they began: the list may be read again meanwhile, and what others changed since isn't written over. */
  const [writing, write] = useState(can.change ? typed?.hit : undefined);
  const [wrong, say] = useState("");
  // Read again after somebody else changed it, until the list has that one too.
  const [newer, renew] = useState<Hit>();
  const hit = newer && (newer._seq_no ?? 0) > (listed._seq_no ?? 0) ? newer : listed;
  /** Which version the next change is of. Null once it's deleted: then it's made again. */
  const version = useRef<Hit | null>(undefined);
  const source = hit.source;
  // What's called "." or ".." can't be named in an address.
  const reached = source !== undefined && !idProblem(hit._id);
  // A change is of the document as it was read: one that was changed since then stays.
  const of = (h: Hit) => (h._seq_no !== undefined ? `&if_seq_no=${h._seq_no}&if_primary_term=${h._primary_term}` : "");
  const told = (e: unknown) => (/version.conflict|required seqNo/i.test(why(e)) ? new Changed(why(e)) : e);
  /** As it is this moment, also when no search finds it yet. */
  const newest = async (): Promise<Hit | null> => {
    const at = `${indexPath(hit._index)}/_doc/${encodeURIComponent(hit._id)}${hit._routing ? `?routing=${encodeURIComponent(hit._routing)}` : ""}`;
    const got = await esRaw<Hit>(c.id, "GET", at).catch((e: unknown) => {
      if (why(e) === "HTTP 404") return null;
      throw e;
    });
    return got && { ...hit, _seq_no: got.value._seq_no, _primary_term: got.value._primary_term, source: hitSources(`{"hits":{"hits":[${got.text}]}}`)[0] };
  };
  if (writing)
    return (
      <DocumentEditor
        title={hit._id}
        text={formatJson(writing.source!)}
        typed={typed}
        keep={(to, sent) => keep(to && { ...to, hit: writing }, sent)}
        close={() => {
          write(undefined);
          // Somebody else's change is known by now, so the list has it too.
          if (version.current !== undefined) saved();
        }}
        newest={async () => {
          version.current = await newest();
          return version.current && (version.current.source ?? "{}");
        }}
        save={async (_, text) => {
          const now = version.current === undefined ? writing : version.current;
          const r = writeRequest(hit._index, hit._id, { routing: hit._routing, create: !now });
          await esJson(c.id, r.method, r.path + (now ? of(now) : ""), text).catch((e) => {
            throw told(e);
          });
          write(undefined);
          saved();
        }}
      />
    );
  return (
    <Beside
      title={hit._id}
      close={close}
      actions={
        reached && (
          <>
            {can.change && (
              <button className="rp-place rp-more" title="Change it" aria-label="Change it" onClick={() => ((version.current = undefined), say(""), write(typed?.hit ?? hit))}>
                <Pencil />
              </button>
            )}
            {can.manage && (
              <button
                className="rp-place rp-more"
                title="Delete it"
                aria-label="Delete it"
                onClick={async () => {
                  if (!(await confirmAction(`Delete this document? ${hit._id} is gone from ${hit._index} as soon as you do.`, { action: "Delete", danger: true }))) return;
                  try {
                    const r = deleteRequest(hit._index, hit._id, hit._routing);
                    await esJson(c.id, r.method, r.path + of(hit));
                    close();
                    saved();
                  } catch (e) {
                    if (!(told(e) instanceof Changed)) return say(why(e));
                    try {
                      const now = await newest();
                      if (now) renew(now);
                      else (close(), saved());
                      if (now) say("It isn't deleted: somebody changed it since you opened it. This is how it is now.");
                    } catch (e) {
                      say(why(e));
                    }
                  }
                }}
              >
                <Trash2 />
              </button>
            )}
          </>
        )
      }
    >
      {wrong && (
        <p className="se-refused" role="alert">
          {wrong}
        </p>
      )}
      {around && (
        <button className="ns-follow se-around" onClick={around}>
          <ListTree />
          What came around it
        </button>
      )}
      <dl className="ns-row">
        {[...sourceCells(source)].map(([name, v]) => (
          <div key={name}>
            <dt>{name}</dt>
            <dd data-code={/^[[{]/.test(readable(v)) || undefined}>{v === "" ? <i>empty</i> : v === "null" ? <i>null</i> : <Long text={readable(v)}>{(shown) => shown}</Long>}</dd>
            {narrow?.(name, v) && (
              <>
                <button className="rp-place rp-more" title="Only these" aria-label={`Only where ${name} is this`} onClick={() => narrow(name, v)!(false)}>
                  <Plus />
                </button>
                <button className="rp-place rp-more" title="All but these" aria-label={`Not where ${name} is this`} onClick={() => narrow(name, v)!(true)}>
                  <Minus />
                </button>
              </>
            )}
            <button className="rp-place rp-more" title="Copy" aria-label={`Copy ${name}`} onClick={() => void copyOrSay(v)}>
              <Copy />
            </button>
          </div>
        ))}
      </dl>
      {source === undefined ? <p className="ns-comment">This index doesn&apos;t keep its documents, only what finds them.</p> : <Json text={source} />}
    </Beside>
  );
}
