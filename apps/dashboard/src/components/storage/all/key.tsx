import { useEffect, useRef, useState } from "react";
import { Search } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { Link } from "@/components/link";
import { agoMs, type AccessKey, type Bucket, type CreatedKey } from "@/lib/storage-api";
import { showNotice } from "@/lib/notice";
import { useWorkspace } from "@/lib/workspace-store";
import { cardHref, openHref } from "../../resource/address";
import { Beside } from "../../resource/beside";
import { why } from "../../resource/bucket/data";
import { KeyForm } from "../../resource/bucket/keys";
import { CopyButton } from "../../resource/copy";
import { Choice } from "../../resource/settings";
import { Button } from "../../resource/states";
import { deleteKey, idle, makeKey } from "./data";

export const may: Record<AccessKey["permission"], string> = { read: "Read", write: "Read and write", admin: "Everything" };

/** A bucket's page in the project it's in, else its own. */
export function useBucketHref() {
  const { projects } = useWorkspace();
  return (name: string) => {
    const home = projects.find((p) => p.resources.some((r) => r.kind === "bucket" && r.ref === name));
    return { home, href: home ? cardHref(home.id, `bucket:${name}`) : openHref(`bucket:${name}`) };
  };
}

/** One key: what it opens, when it was used, and deleting it. A key is never changed. */
export function KeyBeside({ of: k, env, close }: { of: AccessKey; /** What to paste, with its secret, while this page is open since it was made. */ env?: string; close: () => void }) {
  const [busy, work] = useState(false);
  const fresh = useRef<HTMLDivElement>(null);
  // The form that made it is gone, and copying it is what comes next.
  useEffect(() => fresh.current?.querySelector("button")?.focus({ preventScroll: true }), []);
  const page = useBucketHref();
  const drop = async () => {
    const used = k.last_used_at ? `It was used ${agoMs(k.last_used_at)}. What uses it can't open its buckets any more.` : "Nobody has used it.";
    if (!(await confirmAction(`Delete the key ${k.name}? ${used} It can't be brought back.`))) return;
    work(true);
    try {
      await deleteKey(k);
      close();
      showNotice({ text: `${k.name} doesn't work any more` });
    } catch (e) {
      work(false);
      showNotice({ text: `${k.name} wasn't deleted. ${why(e)}` });
    }
  };
  return (
    <Beside title={k.name} label={`Key ${k.name}`} close={close}>
      <div className="sa-key">
        {env && (
          <div ref={fresh} className="bk-code sa-made" data-first>
            <pre>{env}</pre>
            <div>
              <small data-now>Copy it now. The secret isn&apos;t shown again.</small>
              <CopyButton secret={() => Promise.resolve(env)} />
            </div>
          </div>
        )}
        {idle(k) && <p>Never used, and made {agoMs(k.created_at)}. If nobody knows what it&apos;s for, delete it.</p>}
        <dl>
          <dt>Opens</dt>
          <dd>
            {k.buckets
              ? k.buckets.map((name) => (
                  <Link key={name} href={page(name).href}>
                    {name}
                  </Link>
                ))
              : "Every bucket, new ones too"}
          </dd>
          <dt>May</dt>
          <dd>{{ read: "Read files", write: "Read, write and delete files", admin: k.buckets ? "Read and change files and settings, and delete what it opens" : "Everything in storage, users and policies too" }[k.permission]}</dd>
          <dt>Last used</dt>
          <dd>{k.last_used_at ? agoMs(k.last_used_at) : "Never"}</dd>
          <dt>Made</dt>
          <dd>
            {agoMs(k.created_at)}
            {k.by && k.by.kind !== "operator" && ` by ${k.by.name}`}
          </dd>
          <dt>Key ID</dt>
          <dd>
            <code>{k.id}</code>
          </dd>
        </dl>
        <Button disabled={busy} onClick={() => void drop()}>
          {busy ? "Deleting it" : "Delete key"}
        </Button>
      </div>
    </Beside>
  );
}

const rights = [
  ["read", "Read"],
  ["write", "Read and write"],
  ["admin", "Everything"],
] as const;
/** The server's own rules: one that may do everything everywhere is the account's root. */
const says = (right: AccessKey["permission"], every: boolean) =>
  ({
    read: "It can read files, and change nothing.",
    write: "It can read, add, replace and delete files.",
    admin: every ? "It can do everything in storage, users and policies too." : "It can read and change files and settings, and delete what it opens.",
  })[right];
const opens = (every: boolean, picked: readonly string[]) => {
  if (every) return "It opens every bucket there is, and each one made later.";
  if (!picked.length) return "Pick what it opens.";
  return picked.length === 1 ? `It opens ${picked[0]} and nothing else, and is listed in that bucket's settings.` : `It opens those ${picked.length} buckets and nothing else.`;
};
/** One for several buckets. A key for one is made here too, and is in that bucket's settings afterwards. */
export function NewKeyBeside({ buckets, made, close }: { buckets: readonly Bucket[]; made: (key: CreatedKey) => void; close: () => void }) {
  const [every, all] = useState(false);
  const [picked, pick] = useState<ReadonlySet<string>>(new Set());
  const [word, look] = useState("");
  const names = buckets.map((b) => b.name).sort();
  const chosen = names.filter((n) => picked.has(n));
  const seen = names.filter((n) => n.includes(word.trim().toLowerCase()) || picked.has(n));
  return (
    <Beside title="New key" close={close}>
      <div className="sa-new">
        <KeyForm rights={rights} right="read" ready={every || picked.size > 0} make={async (name, right) => made(await makeKey(name, right, every ? null : chosen))} says={(right) => `${opens(every, chosen)} ${says(right, every)}`}>
          <Choice
            label="What it opens"
            value={every ? "every" : "picked"}
            options={[
              ["picked", "Buckets I pick"],
              ["every", "Every bucket, new ones too"],
            ]}
            onChange={(v) => all(v === "every")}
          />
          {!every && (
            <fieldset aria-label="Buckets">
              {names.length > 8 && (
                <label className="sa-find">
                  <Search />
                  <input value={word} placeholder="Find a bucket" aria-label="Find a bucket" onChange={(e) => look(e.target.value)} onKeyDown={(e) => e.key === "Enter" && e.preventDefault()} />
                </label>
              )}
              {seen.map((n) => (
                <label key={n}>
                  <input
                    type="checkbox"
                    checked={picked.has(n)}
                    onChange={(e) => {
                      const next = new Set(picked);
                      if (e.target.checked) next.add(n);
                      else next.delete(n);
                      pick(next);
                    }}
                  />
                  <span>{n}</span>
                </label>
              ))}
              {!seen.length && <p>{names.length ? "No bucket is called that." : "There's no bucket yet."}</p>}
            </fieldset>
          )}
        </KeyForm>
      </div>
    </Beside>
  );
}
/** As a `.env` takes it. `BUCKET` only when it's one. */
export const envOf = (k: CreatedKey, at?: Bucket) =>
  [at && `AWS_ENDPOINT_URL="${at.endpoint}"`, at && `AWS_REGION="${at.region}"`, `AWS_ACCESS_KEY_ID="${k.id}"`, `AWS_SECRET_ACCESS_KEY="${k.secret_access_key}"`, k.buckets?.length === 1 && `BUCKET="${k.buckets[0]}"`].filter(Boolean).join("\n");
