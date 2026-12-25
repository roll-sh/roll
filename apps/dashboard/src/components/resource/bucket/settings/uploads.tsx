import { Fragment, useState } from "react";
import { ChevronDown } from "lucide-react";
import { formatSizeLimit, mimeTypeError, normalizeMimeType, sizeLimitBytes, type CorsRule, type SizeUnit } from "@/lib/storage-api";
import { useOpenCard } from "../../open";
import { AddLine, Folded, Line, Lines, Pick, Setting, TextField } from "../../settings";
import { useHere } from "../data";
import { some } from "../files/words";
import { useChange, type Kept } from "./change";
import { Adder, Is } from "./parts";

const kinds: Record<string, string> = { "image/*": "Pictures", "video/*": "Videos", "audio/*": "Sounds", "application/pdf": "PDF", "text/*": "Text" };
/** "20 MB" in bytes, or why not. Nothing is no limit. */
function sizeOf(typed: string) {
  const [, n, unit = "MB"] = /^([\d.,]+)\s*([kmg]?b)?$/i.exec(typed.trim()) ?? [];
  return typed.trim() && !n ? { bytes: null, error: "Write a size, as 20 MB or 1.5 GB" } : sizeLimitBytes((n ?? "").replace(",", "."), unit.toUpperCase() as SizeUnit);
}

/** What may be put in it. */
export function Uploads({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { change } = useChange(kept);
  const types = b.allowed_mime_types ?? [];
  const set = (to: string[], say: string) => void change({ allowed_mime_types: to.length ? to : null }, say);
  const says = (t: string) => kinds[t] ?? t;
  return (
    <>
      <Setting
        name="Largest file"
        hint="A larger one is refused, wherever it comes from."
        control={
          can.manage ? (
            <TextField
              words
              name="Largest file"
              placeholder="No limit"
              value={b.file_size_limit == null ? "" : formatSizeLimit(b.file_size_limit)}
              wrong={(v) => {
                const { bytes, error } = sizeOf(v);
                return error ?? (bytes === 0 ? "Nothing could be uploaded" : undefined);
              }}
              save={(v) => {
                const { bytes } = sizeOf(v);
                if (bytes !== b.file_size_limit) void change({ file_size_limit: bytes }, bytes === null ? "Files can be any size" : `Files can be up to ${formatSizeLimit(bytes)}`);
              }}
            />
          ) : (
            <Is>{b.file_size_limit == null ? "No limit" : formatSizeLimit(b.file_size_limit)}</Is>
          )
        }
      />
      <Setting name="Kinds of files" hint={types.length ? "Anything else is refused. An upload says itself what it is." : "Any kind can be uploaded."}>
        {types.length > 0 && (
          <Lines>
            {types.map((t) => (
              <Line key={t} label={"Take off " + says(t)} remove={can.manage ? () => set(types.filter((o) => o !== t), types.length === 1 ? "Any kind can be uploaded" : `${says(t)} can't be uploaded`) : undefined}>
                <b data-wide>{says(t)}</b>
                <span className="ls-gap" />
                {says(t) !== t && <span>{t}</span>}
              </Line>
            ))}
          </Lines>
        )}
        {can.manage && (
          <Adder
            of={Object.entries(kinds).filter(([t]) => !types.includes(t))}
            other="Another type…"
            hint="image/png"
            check={(v) => (types.includes(normalizeMimeType(v)) ? "It's here already" : mimeTypeError(v) ? "Write a type, as image/png or image/*" : undefined)}
            add={(v) => set([...types, normalizeMimeType(v)], types.length ? `${says(v)} can be uploaded too` : `Only ${says(v).replace(/^[PVST](?=[a-z])/, (c) => c.toLowerCase())} can be uploaded`)}
          >
            {types.length ? "Add a kind" : "Only take some kinds"}
          </Adder>
        )}
      </Setting>
      <Websites kept={kept} />
    </>
  );
}

const may = {
  Read: ["GET", "HEAD"],
  "Read and upload": ["GET", "HEAD", "PUT", "POST"],
  "Read, upload and delete": ["GET", "HEAD", "PUT", "POST", "DELETE"],
} as Record<string, string[]>;
const sameSet = (a: readonly string[], b: readonly string[]) => a.length === b.length && a.every((v) => b.includes(v));
const mayOf = (methods: readonly string[]) => Object.keys(may).find((k) => sameSet(may[k], methods)) ?? methods.join(", ");
const list = (typed: string) => typed.split(",").map((s) => s.trim()).filter(Boolean);
const bare = (o: string) => o.replace(/^https:\/\//, "");
function originOf(typed: string) {
  if (typed === "*") return typed;
  const full = /^[a-z][a-z0-9+.-]*:\/\//i.test(typed) ? typed : "https://" + typed;
  return full.replace(/\/+$/, "");
}
const wrongOrigin = (typed: string) => (/^(\*|[a-z][a-z0-9+.-]*:\/\/[^\s/?#]+)$/i.test(originOf(typed)) ? undefined : "Write a website, as shop.acme.com");

/** CORS: a browser asks before a page of another site reads or uploads here. */
function Websites({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { change } = useChange(kept);
  const [open, show] = useState<number | null>(null);
  const rules = b.cors;
  const set = (to: CorsRule[], say: string) => void change({ cors: to }, say);
  const one = (i: number, to: Partial<CorsRule>, say = "Saved") => set(rules.map((r, n) => (n === i ? { ...r, ...to } : r)), say);
  return (
    <Folded title="Websites that can use it from the browser" says={rules.length ? some(rules.flatMap((r) => r.allowed_origins).length, "website") : "None"}>
      {rules.length > 0 && (
        <Lines>
          {rules.map((r, i) => (
            <Fragment key={i}>
              <Line label={"Take off " + r.allowed_origins.map(bare).join(", ")} remove={can.manage ? () => (show(null), set(rules.filter((_, n) => n !== i), "Website taken off")) : undefined}>
                <b data-wide title={r.allowed_origins.join(", ")}>
                  {r.allowed_origins.map((o) => (o === "*" ? "Every website" : bare(o))).join(", ")}
                </b>
                <span className="ls-gap" />
                {can.manage ? (
                  <>
                    <Pick plain label="What it can do" value={mayOf(r.allowed_methods)} options={Object.keys(may).map((k) => [k, k] as const)} onChange={(k) => one(i, { allowed_methods: may[k] })} />
                    <button type="button" className="bs-more" aria-expanded={open === i} aria-label="Headers" title="Headers" onClick={() => show(open === i ? null : i)}>
                      <ChevronDown />
                    </button>
                  </>
                ) : (
                  <span>{mayOf(r.allowed_methods)}</span>
                )}
              </Line>
              {open === i && (
                <li className="bs-under">
                  <Setting name="Websites" control={<TextField name="Websites" value={r.allowed_origins.join(", ")} wrong={(v) => (list(v).length ? list(v).map(wrongOrigin).find(Boolean) : "It needs one")} save={(v) => one(i, { allowed_origins: list(v).map(originOf) })} />} />
                  <Setting name="Headers it can send" control={<TextField name="Headers it can send" value={r.allowed_headers.join(", ")} placeholder="None" save={(v) => one(i, { allowed_headers: list(v) })} />} />
                  <Setting name="Headers it can read" control={<TextField name="Headers it can read" value={r.expose_headers.join(", ")} placeholder="None" save={(v) => one(i, { expose_headers: list(v) })} />} />
                  <Setting
                    name="The browser remembers this for"
                    control={
                      <TextField
                        words
                        name="Seconds the browser remembers this for"
                        value={r.max_age_s == null ? "" : `${r.max_age_s} seconds`}
                        placeholder="As it likes"
                        wrong={(v) => (/^(\d+\s*(s|seconds?)?)?$/i.test(v) ? undefined : "Write seconds, as 3600")}
                        save={(v) => one(i, { max_age_s: v ? parseInt(v) : null })}
                      />
                    }
                  />
                </li>
              )}
            </Fragment>
          ))}
        </Lines>
      )}
      {!rules.length && <p className="bs-says">Its files can be shown on any page. Only a page&apos;s own code, which reads or uploads files itself, needs to be let in here. A new website can read until you choose more.</p>}
      {can.manage && (
        <AddLine
          hint="shop.acme.com"
          check={(v) => wrongOrigin(v) ?? (rules.some((r) => r.allowed_origins.includes(originOf(v))) ? "It's here already" : undefined)}
          add={(v) => set([...rules, { allowed_origins: [originOf(v)], allowed_methods: may.Read, allowed_headers: ["*"], expose_headers: ["ETag"], max_age_s: 3600 }], `${bare(originOf(v))} can read files`)}
        >
          Add a website
        </AddLine>
      )}
    </Folded>
  );
}
