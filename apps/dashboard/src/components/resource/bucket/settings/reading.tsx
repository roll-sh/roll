import { Fragment, useEffect, useId, useState } from "react";
import { Folder, Globe } from "lucide-react";
import { Portrait } from "@/components/repo/avatar";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import { noRoute } from "@/lib/not-open";
import { sealed } from "@/lib/storage-buckets";
import { formatBytes } from "@/lib/roll-api";
import { NO_BLOCK, policyError, publicReadPolicy, storageApi, type FolderAccess, type FolderSize, type IamPolicy, type OpenedPage, type OpenedRow, type PublicAccessBlock } from "@/lib/storage-api";
import { usePageAddress } from "../../address";
import { useOpenCard } from "../../open";
import { AskAdmins } from "../../people";
import { Choice, Folded, Line, Lines, Pick, Setting } from "../../settings";
import { WhoCan } from "../../who-can";
import { AppsHere } from "../apps";
import { CopyIt } from "../copy";
import { asked, isOlder, openness, pathOf, rulesOf, setBucket, useBranches, useHere, useInside, why, type Known } from "../data";
import { anyone, openInBranches, privateOver, signedStay } from "../files/doing";
import { moment, some, when } from "../files/words";
import { nameOf, useFolder, within } from "../folder";
import { useChange, type Kept } from "./change";
import { networks, openTo } from "./networks";
import { Adder, folderOf, Is } from "./parts";

export function Reading({ kept }: { kept: Kept }) {
  const { project } = useOpenCard();
  const { main, bucket } = useHere();
  return (
    <>
      <Internet kept={kept} />
      <Folders kept={kept} />
      <Signed kept={kept} />
      <WhoCan name="Open private files" others={openness(bucket) === "private" ? "its sizes and what it costs" : "its sizes, what it costs and its public files"} />
      {bucket.id === main.id && <AppsHere />}
      <Opened key={project.id} />
      <Block kept={kept} />
      <Policy kept={kept} />
    </>
  );
}

const privates = (b: Known) => Object.values(rulesOf(b)).filter((a) => a === "private").length + (b.private_folders ?? 0);
function Internet({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { change } = useChange(kept);
  const edits = can.manage && can.contents;
  const all = b.public_access_blocked;
  const blocked = all || b.public_access_block?.block_public_policy;
  const is = openness(b);
  const address = (b.public_url ?? b.url).replace(/\/$/, "") + "/";
  const except = privates(b);
  const opens = Object.values(rulesOf(b)).filter((a) => a === "public").length;
  const still = openInBranches(useBranches(b).value, "");
  const [closed, close] = useState<string>();
  const flip = async (open: boolean) => {
    if (open && !(await confirmAction(`Make ${b.name} public? Anyone who has an address can open ${b.objects && !b.parent ? `any of its ${some(b.objects, "file")}` : "any file in it"}${except ? `, except in ${some(except, "private folder")}` : ""}.`, { action: "Make it public", keep: "Keep it private" }))) return;
    if (!open && !(await confirmAction(`Make ${b.name} private? Its files' addresses stop working for whoever has no key${opens ? `, except in ${some(opens, "public folder")}` : ""}. ${signedStay(b)}${still ? ` ${still}.` : ""}`, { action: "Make it private", keep: "Keep it public" }))) return;
    close(open ? undefined : b.name);
    await change({ public: open }, `${b.name} is ${open ? "public" : "private"}`);
  };
  return (
    <Setting
      name="On the internet"
      hint={
        <>
          {!all && b.folders === null ? "The rules of its folders can't be read, so nobody gets in from outside until they're replaced below. Keys go on working." : all ? `Whoever runs this roll keeps every bucket private${b.public ? ", so this one is too, though it's set to public" : ""}. A file opens only with a key, or with a link that ends.` : sealed(b) && (b.public || b.policy_public) ? "It's set to public, but that's blocked below, so a file opens only with a key." : b.public ? "Anyone who has a file's address can open it. Nobody can list what's in it." : is === "partly" ? "A file opens with a key or a link that ends, except in the public folders below." : b.policy_public ? "It's private, and its policy below opens files to anyone." : "A file opens only with a key, or with a link that ends."}
          {!all && !b.public && blocked && " Making it public is blocked below."}
          {!b.public && closed === b.name && ` ${signedStay(b)}`}
          {is === "private" && still && ` ${still}.`}
        </>
      }
      control={
        edits && (b.public || !blocked) ? (
          <Choice
            label="On the internet"
            value={b.public ? "public" : "private"}
            options={[
              ["public", "Public"],
              ["private", "Private"],
            ]}
            onChange={(v) => void flip(v === "public")}
          />
        ) : (
          <Is>{b.public && !all ? "Public" : "Private"}</Is>
        )
      }
    >
      {is !== "private" && (
        <div className="bs-address">
          <Globe />
          <code title={address}>{address.replace(/^https?:\/\//, "")}</code>
          <span>and the file&apos;s path</span>
          <CopyIt text={address} what="the public address" />
        </div>
      )}
    </Setting>
  );
}

/** How much is in each folder that has a rule. `null`: nothing now. */
function useRuled(b: Known) {
  const paths = Object.keys(rulesOf(b)).sort();
  const got = useKnown<Record<string, FolderSize | null>>(paths.length ? `${pathOf(b.name)}/ruled` : null, {
    every: 60_000,
    read: async () => {
      const out: Record<string, FolderSize | null> = {};
      const left = paths.slice(0, 60);
      const ask = async () => {
        for (let p = left.pop(); p !== undefined; p = left.pop()) {
          const list = await asked(storageApi.objects(b.name, { prefix: p, delimiter: "/", limit: 1 }));
          const size = list.sizes?.[p];
          if (size || (list.sizes && !list.counting)) out[p] = size?.objects ? size : null;
        }
      };
      await Promise.all(Array.from({ length: 6 }, ask));
      return out;
    },
  });
  const all = paths.join("\n");
  const { again } = got;
  useEffect(() => void (all && again()), [all, again]);
  return got.value ?? {};
}

const FEW = 8;
function Folders({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { change, send } = useChange(kept);
  const branches = useBranches(b).value;
  const inside = useInside(b.name);
  const sizes = useRuled(b);
  const [all, show] = useState(false);
  const edits = can.manage && can.contents;
  const rules = rulesOf(b);
  const lost = b.folders === null;
  const blocked = b.public_access_blocked || b.public_access_block?.block_public_policy;
  /** The server replaces them only while something may be public. */
  const stuck = lost && blocked;
  const paths = Object.keys(rules).sort();
  /** What can't be read is replaced whole, and what was closed for that long may open: never by the way. */
  const anew = async (first: Record<string, FolderAccess>) => {
    const rest = b.public || b.policy_public;
    if (!(await confirmAction(`Replace the folders' rules? What they were can't be read or brought back.${rest ? ` ${Object.keys(first).length ? "Everything else" : "Everything"} in ${b.name} is public then.` : ""}`, { action: "Replace them", keep: "Go back" }))) return;
    await kept.save(() => send({ folders: { "": null, ...first } }), { say: "Rules replaced" });
  };
  const set = async (path: string, to: FolderAccess | null) => {
    if (lost) return to ? anew({ [path]: to }) : undefined;
    const folders = { ...rules, ...(to && { [path]: to }) };
    if (!to) delete folders[path];
    const open = anyone({ ...b, folders }, path);
    if (open && !anyone(b, path)) {
      const n = sizes[path]?.objects ?? inside.value?.folders.find((f) => f.path === path)?.objects;
      if (!(await confirmAction(`Make ${path} public? Anyone who has an address can open ${n ? (n === 1 ? "the file in it" : `the ${some(n, "file")} in it`) : "what's in it"}, and what's added later.`, { action: "Make it public", keep: "Keep it private" }))) return;
    }
    const still = openInBranches(branches, path);
    if (!open && anyone(b, path) && still && !(await confirmAction(`Make ${path} private? ${still}. ${signedStay(b)}`, { action: "Make it private", keep: "Keep it public" }))) return;
    await change({ folders: { [path]: to } }, `${path} is ${open ? "public" : "private"}${to ? "" : ", like the rest"}`);
  };
  const free = (inside.value?.folders ?? []).filter((f) => !(f.path in rules)).slice(0, 14);
  const adds: FolderAccess = b.public || b.policy_public ? "private" : "public";
  const kepts = paths.filter((p) => !anyone(b, p)).map((p) => openInBranches(branches, p));
  // The same for every private folder: said once, over them.
  const once = kepts.length > 1 && kepts.every((k) => k === kepts[0]) ? kepts[0] : undefined;
  if (b.folders === undefined || (!paths.length && !b.private_folders && !edits && !lost)) return null;
  return (
    <Setting name={b.public ? "Except these folders" : "Folders of their own"} hint={lost ? `They can't be read: a newer server may have written them.${stuck ? ` They can be replaced once ${b.public_access_blocked ? "whoever runs this roll allows public buckets" : "making it public isn't blocked below"}.` : ""}` : paths.length || b.private_folders ? once && `${once}.` : adds === "private" ? "A folder can stay private while the rest is public." : "A folder can be public while the rest is private."}>
      {(paths.length > 0 || !!b.private_folders) && (
        <Lines>
          {(all ? paths : paths.slice(0, FEW)).map((path) => {
            const over = privateOver(b, path);
            const size = sizes[path];
            const shut = !anyone(b, path);
            const also = shut ? [openTo(networks(b.policy, b.name, path)), !once && openInBranches(branches, path)].filter(Boolean) : [];
            return (
              <Fragment key={path}>
                <Line remove={edits ? () => void set(path, null) : undefined} label={`${path} like the rest`}>
                  <Folder />
                  <b data-wide title={path}>
                    {path}
                  </b>
                  <span className="ls-gap" />
                  <span className="ls-less">{over ? `Private, as ${over} is` : size === null ? "Nothing in it now" : size && `${some(size.objects, "file")}, ${formatBytes(size.bytes)}`}</span>
                  {edits ? (
                    <Pick
                      plain
                      label={"Who can read " + path}
                      value={rules[path]}
                      options={[
                        ["private", "Private"],
                        ["public", "Public"],
                      ]}
                      onChange={(to) => void set(path, to)}
                    />
                  ) : (
                    <span>{rules[path] === "public" ? "Public" : "Private"}</span>
                  )}
                </Line>
                {also.length > 0 && <li className="bs-also">{also.join(". ")}</li>}
              </Fragment>
            );
          })}
          {paths.length > FEW && !all && (
            <button type="button" className="ls-add" onClick={() => show(true)}>
              Show {paths.length - FEW} more
            </button>
          )}
          {!!b.private_folders && (
            <Line>
              <span data-wide>
                {some(b.private_folders, "private folder")}, without {b.private_folders === 1 ? "its name" : "their names"}. <AskAdmins />
              </span>
            </Line>
          )}
        </Lines>
      )}
      {edits && !stuck && !(adds === "public" && blocked) && (
        <Adder
          of={free.map((f) => [f.path, <span key={f.path} className="bs-of"><Folder />{f.path}<small>{formatBytes(f.bytes)}</small></span>] as const)}
          other="Another folder…"
          hint="reports/2026/"
          check={(v) => (folderOf(v) in rules ? "It has one already" : /\/\//.test(v) ? "That isn't a folder" : undefined)}
          add={(v) => void set(folderOf(v), adds)}
        >
          {adds === "private" ? "Keep a folder private" : "Make a folder public"}
        </Adder>
      )}
      {edits && lost && !stuck && (
        <button type="button" className="ls-add" onClick={() => void anew({})}>
          Go on without rules for folders
        </button>
      )}
    </Setting>
  );
}

/** Ends what was signed for the bucket so far, whoever signed it. */
export function Signed({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const until = b.signed_until;
  if (until === undefined || !can.manage) return null;
  const n = b.branches.length;
  const end = async () => {
    if (!(await confirmAction(`End all signed addresses of ${b.name}? Shared links stop working at once, also in apps that saved them. This can't be undone. Whoever has a key can make new ones.${n ? ` ${n === 1 ? "Its branch's" : `Its ${n} branches'`} addresses keep working.` : ""}`, { action: "End them all", keep: "Keep them" }))) return;
    await kept.save(() => asked(storageApi.endSigned(b.name)).then(({ signed_until }) => setBucket(b.name, (now) => ({ ...now, signed_until }))), { say: "Signed addresses ended" });
  };
  return (
    <Setting
      name="Signed addresses"
      hint={`One opens a single file for whoever has it, until its time is up.${until ? ` All from before ${moment(until)} are ended.` : ""}`}
      control={
        <button type="button" className="ls-button" onClick={() => void end()}>
          End them all
        </button>
      }
    />
  );
}

const does: Record<string, string> = { preview: "looked at", download: "downloaded", link: "made a link to", upload_link: "made an upload link for", link_ended: "ended a link to" };
const SHOWN = 6;
/** Who opened what's private here. */
function Opened() {
  const { bucket: b } = useHere();
  const { go } = usePageAddress();
  const { visit } = useFolder();
  const first = useKnown<OpenedPage>(isOlder() ? null : `${pathOf(b.name)}/opened`, { every: 30_000, read: () => asked(storageApi.opened(b.name)) });
  const [older, add] = useState<Older | null>(null);
  const [n, show] = useState(SHOWN);
  const [state, say] = useState<{ busy?: boolean; wrong?: string }>({});
  useEffect(() => (add(null), show(SHOWN), say({})), [b.name]);
  const rows = [...(first.value?.rows ?? []), ...(older?.rows ?? [])].filter((r, i, all) => all.findIndex((x) => x.id === r.id) === i);
  const next = older ? older.next : first.value?.next;
  const more = async () => {
    show(n + 50);
    if (rows.length > n + 50 || !next) return;
    say({ busy: true });
    try {
      const got = await asked(storageApi.opened(b.name, { cursor: next }));
      add({ rows: [...(older?.rows ?? []), ...got.rows], next: got.next });
      say({});
    } catch (e) {
      say({ wrong: why(e) });
    }
  };
  // Only where the server has it.
  if (isOlder() || noRoute(first.error)) return null;
  const line = (r: OpenedRow) => (
    <Line key={r.id}>
      <Portrait name={r.by.name} size={22} />
      <b>{r.by.kind === "operator" ? "Whoever runs roll" : r.by.kind === "token" ? `Key ${r.by.name}` : r.by.name}</b>
      <span>{r.refused ? "couldn't open" : r.how === "many" ? `opened ${some(r.count, "more file")}` : (does[r.how] ?? "opened")}</span>
      {r.how !== "many" &&
        (r.item ? (
          <button type="button" className="bs-file" title={r.item} onClick={() => (visit(within(r.item!), true), go({ place: "files" }))}>
            {nameOf(r.item)}
          </button>
        ) : (
          <span>a private file</span>
        ))}
      <span className="ls-gap" />
      {r.count > 1 && r.how !== "many" && <span className="ls-less">{r.count} times</span>}
      <time title={moment(r.at)}>{when(r.at)}</time>
    </Line>
  );
  return (
    <Setting name="Opened files" hint="Who opened, downloaded or shared a private file from here in the last 90 days. What apps open with keys of their own isn't in it.">
      {first.value ? (
        rows.length ? (
          <>
            <Lines>{rows.slice(0, n).map(line)}</Lines>
            {(rows.length > n || next) && (
              <button type="button" className="ls-add" disabled={state.busy} onClick={() => void more()}>
                {state.busy ? "Reading…" : "Show more"}
              </button>
            )}
            {state.wrong && <p className="bs-wrong">{state.wrong}</p>}
          </>
        ) : (
          <p className="bs-none">Nobody has.</p>
        )
      ) : (
        <Unread of={first} what="who opened files" />
      )}
    </Setting>
  );
}
type Older = { rows: OpenedRow[]; next: string | null };

/** A line of a section whose answer isn't there yet, or didn't come. */
export function Unread({ of, what }: { of: { error?: Error; again: () => Promise<void> }; what: string }) {
  return (
    <Lines>
      <Line>
        <span>{of.error ? `Couldn't read ${what}` : "Looking…"}</span>
        {of.error && (
          <button type="button" className="ls-button" data-quiet onClick={() => void of.again()}>
            Try again
          </button>
        )}
      </Line>
    </Lines>
  );
}

const blocks = [
  ["block_public_policy", "Making it public", "Nobody can make the bucket or a folder public, by hand or with a policy."],
  ["restrict_public_buckets", "What's public already", "A public policy lets in only keys of this roll, nobody from outside."],
  ["block_public_acls", "Files made public one by one", "An upload that asks to be public by itself (an S3 ACL) is refused."],
  ["ignore_public_acls", "Files that were made public one by one", "They're private again."],
] as const satisfies readonly (readonly [keyof PublicAccessBlock, string, string])[];
/** S3's Block Public Access, for whoever wants to be sure. */
function Block({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { change } = useChange(kept);
  const now = b.public_access_block ?? NO_BLOCK;
  const on = blocks.filter(([k]) => now[k]).length;
  if (b.public_access_blocked)
    return (
      <Folded title="Block public access" says="All of it">
        <p className="bs-says">Blocked for every bucket by whoever runs this roll, so there&apos;s nothing to set here.</p>
      </Folded>
    );
  return (
    <Folded title="Block public access" says={on === blocks.length ? "All of it" : on ? "Some of it" : "Off"}>
      {blocks.map(([key, name, hint]) => (
        <Setting
          key={key}
          name={name}
          hint={hint}
          control={
            can.manage && can.contents ? (
              <Switch
                checked={now[key]}
                aria-label={"Block: " + name}
                onCheckedChange={(v) => {
                  const to = { ...now, [key]: v };
                  void change({ public_access_block: Object.values(to).some(Boolean) ? to : null }, v ? "Blocked" : "Not blocked any more");
                }}
              />
            ) : (
              <Is>{now[key] ? "Blocked" : "Allowed"}</Is>
            )
          }
        />
      ))}
    </Folded>
  );
}

/** A policy that lets anyone in, as far as it can be told before the server reads it. */
function opens(policy: IamPolicy | null) {
  const all = [policy?.Statement ?? []].flat() as { Effect?: string; Principal?: unknown }[];
  return all.some((s) => s.Effect === "Allow" && /^("\*"|\{"AWS":(\["\*"\]|"\*")\})$/.test(JSON.stringify(s.Principal) ?? ""));
}
/** For who knows S3's policies: it says more than the settings above can. */
function Policy({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { put } = useChange(kept);
  const saved = b.policy ? JSON.stringify(b.policy, null, 2) : "";
  const [typed, type] = useState<string>();
  const [state, say] = useState<{ busy?: boolean; wrong?: string }>({});
  useEffect(() => (type(undefined), say({})), [b.name]);
  const reason = useId();
  const text = typed ?? saved;
  const save = async () => {
    const wrong = policyError(text);
    if (wrong) return say({ wrong });
    const policy = text.trim() ? (JSON.parse(text) as IamPolicy) : null;
    if (opens(policy) && !opens(b.policy) && !(await confirmAction("Save a policy that lets anyone in? It counts besides the settings above, and does what it allows for everybody.", { action: "Save it", keep: "Go back" }))) return;
    say({ busy: true });
    try {
      await put({ policy }, text.trim() ? "Policy saved" : "Policy removed");
      type(undefined);
      say({});
    } catch (e) {
      say({ wrong: why(e) });
    }
  };
  return (
    <Folded title="Bucket policy" says={b.policy_hidden ? "Hidden from you" : b.policy ? (!b.policy_public ? "Set" : sealed(b) ? "For anyone, but blocked" : "Opens files to anyone") : "None"}>
      {b.policy_hidden ? (
        <p className="bs-says">
          There&apos;s a policy, and it names a private folder, so it isn&apos;t shown to you. <AskAdmins />
        </p>
      ) : !can.manage || !can.contents ? (
        saved ? <pre className="bs-policy">{saved}</pre> : <p className="bs-says">None.</p>
      ) : (
        <>
          <p className="bs-says">Written as on S3, for what the settings above can&apos;t say. Where it allows or refuses something, that counts too.</p>
          <textarea className="bs-policy" value={text} aria-label="Bucket policy" aria-invalid={!!state.wrong} aria-describedby={state.wrong && reason} spellCheck={false} rows={Math.min(18, Math.max(5, text.split("\n").length))} placeholder="None" onChange={(e) => (type(e.target.value), say({}))} />
          {state.wrong && (
            <p id={reason} className="bs-wrong" role="alert">
              {state.wrong}
            </p>
          )}
          <div className="bs-acts">
            {typed !== undefined && typed !== saved ? (
              <>
                <button type="button" className="ls-button" disabled={state.busy} onClick={() => void save()}>
                  {state.busy ? "One moment…" : text.trim() ? "Save policy" : "Remove policy"}
                </button>
                <button type="button" className="ls-button" data-quiet disabled={state.busy} onClick={() => (type(undefined), say({}))}>
                  Put it back
                </button>
              </>
            ) : (
              !saved && (
                <button type="button" className="ls-button" onClick={() => type(JSON.stringify(publicReadPolicy(b.name), null, 2))}>
                  Start from one that opens every file
                </button>
              )
            )}
          </div>
        </>
      )}
    </Folded>
  );
}
