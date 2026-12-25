import { useEffect, useRef, useState, type ReactNode } from "react";
import { Download, Eye, FolderInput, Globe, Lock, PenLine, Trash2 } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { copyPlain } from "@/lib/copy-plain";
import { noRoute } from "@/lib/not-open";
import { formatBytes } from "@/lib/roll-api";
import { storageApi, type Bucket, type FileLink, type LinkList, type ObjectInfo, type ObjectVersion } from "@/lib/storage-api";
import { usePageAddress } from "../../address";
import { Beside } from "../../beside";
import { useOpenCard } from "../../open";
import { AskAdmins } from "../../people";
import { Button } from "../../states";
import { CopyIt } from "../copy";
import { asked, isOlder, why } from "../data";
import { nameOf } from "../folder";
import { download } from "./doing";
import { endOf, kindWord, Sign } from "./look";
import { renders, usePicture } from "./picture";
import { compare, unseenBytes, useListing, type Item, type Listing, type Shelf } from "./shelf";
import { inside } from "./tree";
import { moment, some, unnamed } from "./words";

/** Where a file is on the web, for whoever may open it. */
export const addressOf = (b: Bucket, path: string) => (b.public_url ?? b.url).replace(/\/$/, "") + "/" + path.split("/").map(encodeURIComponent).join("/");

/** Asked for while it's on screen, and kept nowhere else. */
function useAnswer<T>(ask: () => Promise<T>, of: string) {
  const [got, set] = useState<{ of: string; value?: T; error?: Error }>({ of });
  const [turn, next] = useState(0);
  const latest = useRef(ask);
  latest.current = ask;
  useEffect(() => {
    let gone = false;
    // The keys may be on their way through many of them.
    const id = setTimeout(() => {
      asked(latest.current()).then(
        (value) => gone || set({ of, value }),
        (error: Error) => gone || set({ of, error }),
      );
    }, 140);
    return () => {
      gone = true;
      clearTimeout(id);
    };
  }, [of, turn]);
  return { ...(got.of === of ? got : {}), again: () => next((n) => n + 1) } as { value?: T; error?: Error; again: () => void };
}

type Props = {
  bucket: Bucket;
  item: Item;
  /** Pictures are on in the list, so one of a public file is shown right away. */
  pictures: boolean;
  close: () => void;
  move?: Move;
  remove?: () => void;
  changed: () => void;
};
type Move = (how: "name" | "place" | "copy") => void;
/** Said where Delete would be, to whoever can't. */
export const ADMINS_DELETE = "A project admin deletes files";
const Deleters = () => (
  <p className="bx-deleters">
    {ADMINS_DELETE}. <AskAdmins />
  </p>
);
/** Another name, another place, or a second one of it: that takes no name away, so it isn't an admin's alone. */
const Moves = ({ move, all }: { move: Move; all: boolean }) =>
  !all ? (
    <Button onClick={() => move("copy")}>
      <FolderInput />
      Copy
    </Button>
  ) : (
    <>
      <Button onClick={() => move("name")}>
        <PenLine />
        Rename
      </Button>
      <Button onClick={() => move("place")}>
        <FolderInput />
        Move
      </Button>
    </>
  );
/** All about one file but what's in it: that's fetched when it's asked for, and for a private file asked for every time. */
export function Details({ bucket: b, item, pictures, close, move, remove, changed }: Props) {
  const { can } = useOpenCard();
  const { path, name, open } = item;
  const info = useAnswer<ObjectInfo>(() => storageApi.object(b.name, path), path + item.at);
  const links = useAnswer<Pick<LinkList, "links">>(() => (can.contents && !isOlder() ? storageApi.links(b.name, { key: path }) : Promise.resolve({ links: [] })), path);
  // Links and who opened what, where the server keeps them.
  const kept = !isOlder() && !noRoute(links.error);
  const [seen, see] = useState(open && pictures);
  const [wrong, say] = useState("");
  const address = open ? addressOf(b, path) : `s3://${b.name}/${path}`;
  const i = info.value;
  return (
    <Beside title={name} close={close}>
      <div className="bx-look" data-seen={(seen && renders(item)) || undefined}>
        {seen && renders(item) ? (
          <Shown bucket={b.name} item={item} />
        ) : (
          <>
            <Sign of={item} />
            {renders(item) && (
              <Button onClick={() => see(true)}>
                <Eye />
                Show preview
              </Button>
            )}
            <small>{renders(item) ? !open && kept && "Adds you to Opened files" : "Download it to see what's in it"}</small>
          </>
        )}
      </div>
      <dl>
        <dt>Size</dt>
        <dd>{formatBytes(item.bytes)}</dd>
        <dt>Kind</dt>
        <dd title={item.type ?? undefined}>{[kindWord(item), endOf(name).toUpperCase()].filter(Boolean).join(", ")}</dd>
        {item.at !== undefined && (
          <>
            <dt>Changed</dt>
            <dd>{moment(item.at)}</dd>
          </>
        )}
        <dt>Who can open it</dt>
        <dd>
          {open ? <Globe /> : <Lock />}
          {open ? "Anyone with its address" : "Only who has access"}
        </dd>
      </dl>
      <div className="bx-address">
        <code title={address}>{address.replace(/^https?:\/\//, "")}</code>
        <CopyIt text={address} what="the address" />
      </div>
      <div className="bx-acts">
        <Button onClick={() => void download(b.name, [path], say)}>
          <Download />
          Download
        </Button>
        {move && <Moves move={move} all={!!remove} />}
        {remove && (
          <Button data-danger onClick={remove}>
            <Trash2 />
            Delete
          </Button>
        )}
      </div>
      {!remove && <Deleters />}
      {wrong && <p className="bx-wrong">{wrong}</p>}
      {can.contents && <Links bucket={b} path={path} open={open} list={links} kept={kept} />}
      {b.versioning && <Versions bucket={b} path={path} mayDelete={!!remove} changed={changed} />}
      {i ? <More of={i} bucket={b} open={i.public ?? open} /> : info.error && <Unheard what="how it's stored" again={info.again} />}
    </Beside>
  );
}

function Shown({ bucket, item }: { bucket: string; item: Item }) {
  const { src, error } = usePicture(bucket, item, 640);
  if (src) return <img src={src} alt={item.name} />;
  return error ? (
    <>
      <Sign of={item} />
      <small>No preview: {error}</small>
    </>
  ) : null;
}

function Part({ title, act, children }: { title: string; act?: ReactNode; children?: ReactNode }) {
  return (
    <section className="bx-part">
      <header>
        <h3>{title}</h3>
        {act}
      </header>
      {children}
    </section>
  );
}

const lives = [
  ["1 hour", 3600],
  ["1 day", 86_400],
  ["7 days", 7 * 86_400],
] as const;
const makerOf = (l: FileLink) => l.by.person ?? l.by.name;
/** Links to this one file that stop by themselves, or when somebody ends them. */
function Links({ bucket: b, path, open, list, kept }: { bucket: Bucket; path: string; open: boolean; list: { value?: Pick<LinkList, "links">; error?: Error; again: () => void }; kept: boolean }) {
  const { go } = usePageAddress();
  const [said, say] = useState<{ ok?: string; wrong?: string }>({});
  const make = async (seconds: number) => {
    try {
      const { url, expires_at } = await asked(storageApi.presign(b.name, path, "GET", seconds));
      await copyPlain(url);
      say({ ok: `Copied. Works until ${moment(expires_at)}.` });
    } catch (e) {
      say({ wrong: why(e) });
    }
    list.again();
  };
  const links = list.value?.links ?? [];
  return (
    <Part
      title="Links"
      act={
        <Menu>
          <MenuTrigger className="rp-place">Make a link</MenuTrigger>
          <MenuPopup align="end">
            {lives.map(([label, seconds]) => (
              <MenuItem key={label} onClick={() => void make(seconds)}>
                Works for {label}
              </MenuItem>
            ))}
          </MenuPopup>
        </Menu>
      }
    >
      {said.ok && <p role="status">{said.ok}</p>}
      {said.wrong && <p className="bx-wrong">{said.wrong}</p>}
      {links.map((l) => (
        <div className="bx-link" key={l.id}>
          <span>
            {makerOf(l)}
            <small>
              until {moment(l.expires_at)}, {l.opened ? `opened ${l.opened === 1 ? "once" : some(l.opened, "time")}` : "not opened yet"}
            </small>
          </span>
          <button
            className="rp-place"
            onClick={() =>
              void asked(storageApi.endLink(b.name, l.id)).then(
                () => (say({ ok: "Ended. It doesn't open the file any more." }), list.again()),
                (e) => say({ wrong: why(e) }),
              )
            }
          >
            End
          </button>
        </div>
      ))}
      {kept && list.error && <Unheard what="its links" again={list.again} />}
      <p>
        {!kept && (b.signed_until === undefined ? "Nobody can end a link before its time, short of deleting the file. " : "One link can't be ended by itself before its time, only all signed addresses of the bucket, in Settings. ")}
        {!links.length && !said.ok && (open ? "Anyone can use its address, so it needs none. " : "A link opens this one file for whoever has it, until it stops. ")}
        Links your apps sign with their own keys aren&apos;t listed here: they stop when{" "}
        <button className="bx-inline" onClick={() => go({ place: "settings", item: "keys" })}>
          the key is ended
        </button>
        {b.signed_until !== undefined && " or all signed addresses are"}.
      </p>
    </Part>
  );
}

const Unheard = ({ what, again }: { what: string; again: () => void }) => (
  <p className="bx-part">
    Couldn&apos;t read {what}.{" "}
    <button className="bx-inline" onClick={again}>
      Try again
    </button>
  </p>
);

/** Every version of this one name, the newest first, until there are as many as wanted. */
async function versionsOf(bucket: string, path: string, wanted: number) {
  const all: ObjectVersion[] = [];
  for (let cursor: string | null = null; ; ) {
    const p: Awaited<ReturnType<typeof storageApi.versions>> = await storageApi.versions(bucket, { prefix: path, limit: wanted - all.length, cursor });
    const own = p.versions.filter((v) => v.key === path);
    all.push(...own);
    cursor = p.next_cursor;
    // Names come in order, so once there's another one all of this one were there.
    const more = !!cursor && own.length === p.versions.length;
    if (!more || all.length >= wanted) return { all, more };
  }
}
const FEW = 100;
/** What a file was. `gone`: it's deleted, so all of it is here. */
function Versions({ bucket: b, path, mayDelete, changed, gone }: { bucket: Bucket; path: string; mayDelete: boolean; changed: () => void; gone?: boolean }) {
  const [wanted, want] = useState(FEW);
  const list = useAnswer(() => versionsOf(b.name, path, wanted), `${path}\n${wanted}`);
  const last = useRef(list.value);
  if (list.value) last.current = list.value;
  const [said, say] = useState<{ ok?: string; wrong?: string }>({});
  const [busy, work] = useState(false);
  // Where nothing deleted is kept, the first press only asks.
  const { all = [], more = false } = last.current ?? {};
  if (!last.current) return list.error ? <Unheard what="its versions" again={list.again} /> : null;
  if (all.length < 2 && !said.ok && !gone) return null;
  const remove = (v: ObjectVersion) =>
    asked(storageApi.deleteObject(b.name, path, v.version_id)).then(
      () => (say({ ok: `The version of ${moment(v.last_modified)} is ${b.recover_days ? `in the trash for ${some(b.recover_days, "day")}` : "gone"}.` }), list.again(), changed()),
      (e) => say({ wrong: why(e) }),
    );
  const removeOne = async (v: ObjectVersion) => {
    const says = v.delete_marker
      ? `Delete the note that it was deleted ${moment(v.last_modified)}? The versions beside it stay.`
      : `Delete the version of ${moment(v.last_modified)}? ${formatBytes(v.size)}. ${b.recover_days ? `It's in the trash for ${some(b.recover_days, "day")} and can be brought back until then.` : "It can't be brought back then."} The other versions stay.`;
    if (await confirmAction(says, { action: "Delete", danger: true })) await remove(v);
  };
  /** All that are listed, the oldest first. What it was deleted with goes last, and only when nothing else is left. */
  const removeAll = async () => {
    const files = all.filter((v) => !v.delete_marker);
    const [n, bytes] = [some(files.length, "version"), formatBytes(files.reduce((n, v) => n + v.size, 0))];
    if (!(await confirmAction(`Delete ${more ? `these ${n}` : files.length === 1 ? "its only version" : `all ${n}`} of ${nameOf(path)}? ${bytes}. ${b.recover_days ? `They're in the trash for ${some(b.recover_days, "day")}.` : "Nothing of it can be brought back then."}`, { action: "Delete", danger: true }))) return;
    work(true);
    let [done, stay, wrong] = [0, 0, ""];
    for (const v of [...[...files].reverse(), ...(more ? [] : all.filter((v) => v.delete_marker).reverse())]) {
      if (v.delete_marker && stay) break;
      await asked(storageApi.deleteObject(b.name, path, v.version_id)).then(
        () => void (v.delete_marker || done++),
        (e) => (stay++, (wrong ||= why(e))),
      );
    }
    work(false);
    say(stay ? { wrong: `${some(stay, "version")} ${stay === 1 ? "is" : "are"} still there. ${wrong}` } : { ok: `${some(done, "version")} deleted.` });
    list.again();
    changed();
  };
  return (
    <Part
      title="Versions"
      act={
        gone &&
        mayDelete &&
        all.some((v) => !v.delete_marker) && (
          <button className="rp-place" disabled={busy} onClick={() => void removeAll()}>
            {busy ? "Deleting" : more ? "Delete these" : "Delete all"}
          </button>
        )
      }
    >
      {said.ok && <p role="status">{said.ok}</p>}
      {said.wrong && <p className="bx-wrong">{said.wrong}</p>}
      {all.map((v) => (
        <div className="bx-link" key={v.version_id}>
          <span>
            {moment(v.last_modified)}
            <small>{v.delete_marker ? "deleted" : `${formatBytes(v.size)}${v.is_latest ? ", this one" : ""}`}</small>
          </span>
          {!v.delete_marker && !v.is_latest && (
            <button className="rp-place rp-more" title="Download" aria-label={"Download the version of " + moment(v.last_modified)} onClick={() => void download(b.name, [path], (wrong) => say({ wrong }), v.version_id)}>
              <Download />
            </button>
          )}
          {mayDelete && !v.is_latest && (
            <button className="rp-place rp-more" disabled={busy} title={b.recover_days ? "Delete" : "Delete for good"} aria-label={"Delete the version of " + moment(v.last_modified)} onClick={() => void removeOne(v)}>
              <Trash2 />
            </button>
          )}
        </div>
      ))}
      {more && (
        <button className="rp-place" disabled={!list.value} onClick={() => want(wanted * 5)}>
          {list.value ? "Show more" : "Reading"}
        </button>
      )}
      {gone && !all.length && <p>Nothing of it is left.</p>}
      {gone && !mayDelete && all.length > 0 && <Deleters />}
    </Part>
  );
}

/** A deleted file whose older versions are still there. They're paid for until they go. */
export function GoneDetails({ bucket: b, path, mayDelete, close, changed }: { bucket: Bucket; path: string; mayDelete: boolean; close: () => void; changed: () => void }) {
  return (
    <Beside title={nameOf(path)} close={close}>
      <div className="bx-address">
        <code title={path}>{path}</code>
        <CopyIt text={path} what="the path" />
      </div>
      <Versions gone bucket={b} path={path} mayDelete={mayDelete} changed={changed} />
    </Beside>
  );
}

/** What few need: how it was stored and what goes out with it. */
function More({ of: i, bucket: b, open }: { of: ObjectInfo; bucket: Bucket; open: boolean }) {
  const lock = i.lock && [i.lock.mode && i.lock.retain_until ? `${i.lock.mode === "COMPLIANCE" ? "by nobody" : "only by who may lift it"} until ${moment(i.lock.retain_until)}` : "", i.lock.legal_hold ? "legal hold" : ""].filter(Boolean).join(", ");
  const rows: [string, string | null | undefined][] = [
    ["Can be deleted", lock],
    ["Type", i.content_type],
    ["Cache", i.cache_control],
    ["Encoding", i.content_encoding],
    ["Language", i.content_language],
    ["Downloads as", i.content_disposition],
    ["Expires", i.expires],
    ["Version", i.version_id === "null" ? null : i.version_id],
    ["ETag", i.etag],
    [i.checksum?.algorithm ?? "", i.checksum?.value],
    ["Uploaded in", i.parts > 1 ? some(i.parts, "part") : null],
    ...Object.entries(i.metadata),
    ...Object.entries(i.tags).map(([k, v]): [string, string] => [k, v || "tag"]),
  ];
  const resized = open && b.api_public_url && renders({ dir: false, type: i.content_type }) ? b.api_public_url.replace("/object/public/", "/render/image/public/") + "/" + i.key.split("/").map(encodeURIComponent).join("/") + "?width=480" : null;
  return (
    <details className="bx-part">
      <summary>How it&apos;s stored</summary>
      <dl>
        {rows
          .filter(([, v]) => v)
          .map(([k, v]) => (
            <div key={k}>
              <dt>{k}</dt>
              <dd title={v!}>{v}</dd>
            </div>
          ))}
      </dl>
      {resized && (
        <>
          <p>In another size. Change the width at the end of the address:</p>
          <div className="bx-address">
            <code title={resized}>{resized.replace(/^https?:\/\//, "")}</code>
            <CopyIt text={resized} what="the smaller picture's address" />
          </div>
        </>
      )}
    </details>
  );
}

/** A folder: how much is in it, and what of it is the most. */
export function FolderDetails({ bucket: b, shelf, item, close, go, move, remove }: { bucket: Bucket; shelf: Shelf; item: Item; close: () => void; go: (to: Item) => void; move?: Move; remove?: () => void }) {
  const ask = { ...inside(item.path), sort: { by: "size", desc: true } as const };
  const list = useListing(shelf, inside(item.path));
  const large = useListing(shelf, list.heard && list.more ? ask : null);
  const from = list.more ? large.items : [...list.items].sort(compare(ask.sort));
  const top = from.slice(0, 7).filter((i) => i.bytes);
  const { hidden } = list;
  return (
    <Beside title={item.name} close={close}>
      <dl>
        {!isOlder() && (
          <>
            <dt>Size</dt>
            <dd>{item.bytes === undefined ? "Not counted yet" : formatBytes(item.bytes)}</dd>
            <dt>Files</dt>
            <dd>{item.count?.toLocaleString("en-US") ?? "Not counted yet"}</dd>
          </>
        )}
        <dt>Who can open it</dt>
        <dd>
          {item.open ? <Globe /> : <Lock />}
          {item.open ? "Anyone with an address" : "Only who has access"}
        </dd>
        {item.at !== undefined && (
          <>
            <dt>Last file put in it</dt>
            <dd>{moment(item.at)}</dd>
          </>
        )}
      </dl>
      <div className="bx-address">
        <code>
          s3://{b.name}/{item.path}
        </code>
        <CopyIt text={`s3://${b.name}/${item.path}`} what="the S3 path" />
      </div>
      {(move || remove) && (
        <div className="bx-acts">
          {move && <Moves move={move} all={!!remove} />}
          {remove && (
            <Button data-danger onClick={remove}>
              <Trash2 />
              Delete
            </Button>
          )}
        </div>
      )}
      {!remove && <Deleters />}
      {top.length > 0 && (
        <Part title="Largest in it">
          <div className="bx-most">
            {top.map((p) => (
              <button key={p.path} onClick={() => go(p)}>
                <Sign of={p} />
                <span>{nameOf(p.path)}</span>
                <small>{formatBytes(p.bytes)}</small>
                <i style={{ transform: `scaleX(${(p.bytes ?? 0) / Math.max(1, item.bytes ?? 0, p.bytes ?? 0)})` }} />
              </button>
            ))}
          </div>
        </Part>
      )}
      {hidden.objects + hidden.prefixes > 0 && <p className="bx-part">{unseen(list)}. <AskAdmins /></p>}
    </Beside>
  );
}
/** "2 private folders and 3 files here, 1.5 GB". */
export function unseen(list: Listing) {
  const bytes = unseenBytes(list);
  return `${unnamed(list.hidden)} here${bytes ? `, ${formatBytes(bytes)}` : ""}`;
}
