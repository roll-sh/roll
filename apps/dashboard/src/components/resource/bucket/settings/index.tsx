import { useState, type ReactNode } from "react";
import { ExternalLink } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { Link } from "@/components/link";
import { notOpen } from "@/lib/not-open";
import { formatBytes } from "@/lib/roll-api";
import { useRunsRoll } from "@/lib/runs-roll";
import { useProjectPeople } from "@/components/workspace/team";
import { bucketTagsError, indexDocumentError, storageApi, type AccessKey } from "@/lib/storage-api";
import { agoMs } from "@/lib/time";
import { workspace } from "@/lib/workspace-store";
import { usePageAddress } from "../../address";
import { useOpenCard } from "../../open";
import { AskAdmins } from "../../people";
import { AddButton, AddLine, DeleteForGood, Line, Lines, Pick, Setting, SettingsPage, TextField, useKept } from "../../settings";
import { KeysThatCan } from "../../who-can";
import { BranchMenu } from "../branches";
import { CopyIt } from "../copy";
import { asked, keeps, openness, useHere } from "../data";
import { moment, some } from "../files/words";
import { mayOf, NewKey, shared, useKeys } from "../keys";
import { endKey } from "../older";
import { useChange, type Kept } from "./change";
import { OldFiles } from "./old-files";
import { Is, Sure } from "./parts";
import { Reading, Unread } from "./reading";
import { Sends } from "./sends";
import { Uploads } from "./uploads";
import "./settings.css";

export function Settings() {
  const kept = useKept();
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  return (
    <SettingsPage
      // A branch has settings of its own, and what's half typed is for the one it was typed for.
      key={b.id}
      kept={kept}
      sections={[
        { id: "reading", title: "Who can read it", children: <><Which /><Reading kept={kept} /></> },
        { id: "keys", title: "Keys", children: <Keys kept={kept} /> },
        { id: "uploads", title: "Uploads", children: <Uploads kept={kept} /> },
        { id: "old", title: "Old files", children: <OldFiles kept={kept} /> },
        { id: "address", title: "Addresses", children: <Addresses kept={kept} /> },
        { id: "events", title: "Events", children: <Sends kept={kept} /> },
        { id: "about", title: "About", children: <About kept={kept} /> },
        ...(can.manage ? [{ id: "delete", title: "Delete", last: true, children: <Delete /> }] : []),
      ]}
    />
  );
}

/** Whose settings these are, where there's more than one it could be, and who may change them. */
function Which() {
  const { main } = useHere();
  const { can } = useOpenCard();
  return (
    <>
      {main.branches.length > 0 && <Setting name="Branch" hint="Each has settings of its own." control={<BranchMenu />} />}
      {!can.manage && (
        <Setting
          hint={
            <>
              Your role can look at these, not change them. <AskAdmins />
            </>
          }
        />
      )}
    </>
  );
}

function Keys({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can, project } = useOpenCard();
  const { people, unseen } = useProjectPeople(project);
  const heard = useKeys(b.name);
  const [making, make] = useState(false);
  /** The one about to go, by its id. */
  const [going, setGoing] = useState("");
  const { keys = [], others = 0, roles = [], other_roles = 0, policies = 0, every } = heard.value ?? {};
  /** Who made it, and whether they're gone where that's sure: a key works on without them. */
  const from = ({ by }: AccessKey) => {
    if (!by || by.kind === "operator") return null;
    const id = by.kind === "person" ? by.id : by.person;
    const here = people?.find((p) => p.user === id);
    const gone = here ? here.inactive && "whose account is turned off" : id && project.id && people && !unseen.length && `who isn't in ${project.name}`;
    return { gone, says: `by ${by.name}${gone ? `, ${gone}` : ""}` };
  };
  const used = (at: number | null) => (at ? `Used ${agoMs(at)}` : "Never used");
  return (
    <>
      {!notOpen(heard.error) && <Setting name="S3 keys" hint="An app or a tool that speaks S3 opens this bucket with one. A link an app signs with a key stops with it.">
        {heard.value ? (
          (keys.length > 0 || others > 0) && (
            <Lines>
              {keys.map((k) => {
                const made = from(k);
                return going === k.id ? (
                  <Line key={k.id}>
                    <b data-wide>{k.name}</b>
                    <span data-wide className="bs-below">{used(k.last_used_at)}. What uses it stops working.</span>
                    <span className="ls-gap" />
                    <Sure no={() => setGoing("")} keep="Keep it" yes="Delete key" go={() => void kept.save(() => endKey(b.name, k.id).then(heard.again), { say: `${k.name} doesn't work any more` })} />
                  </Line>
                ) : (
                  <Line key={k.id} label={"Delete key " + k.name} remove={can.manage ? () => setGoing(k.id) : undefined}>
                    <b data-wide>{k.name}</b>
                    <code className="ls-less">{k.id}</code>
                    {made && <span data-wide={made.gone ? "" : undefined} className={made.gone ? "bs-below" : "ls-less"}>made {made.says}</span>}
                    <span className="ls-gap" />
                    <span className="ls-less" title={k.last_used_at ? moment(k.last_used_at) : undefined}>
                      {used(k.last_used_at)}
                    </span>
                    <span>{mayOf(k)}</span>
                  </Line>
                );
              })}
              {shared("key", others, every?.keys).map((says) => (
                <Line key={says}>
                  <span data-wide>{says}</span>
                </Line>
              ))}
            </Lines>
          )
        ) : (
          <Unread of={heard} what="its keys" />
        )}
        {can.contents && (making ? <NewKey close={() => make(false)} /> : <AddButton onClick={() => make(true)}>New key</AddButton>)}
      </Setting>}
      {(roles.length > 0 || other_roles > 0 || policies > 0) && (
        <Setting name="Roles and policies" hint="They name this bucket. Whoever runs this roll makes and ends them.">
          <Lines>
            {roles.map((r) => (
              <Line key={r.name}>
                <b data-wide>{r.name}</b>
                <span className="ls-less">role</span>
                <span className="ls-gap" />
                <span>{mayOf(r)}</span>
              </Line>
            ))}
            {shared("role", other_roles, every?.roles).map((says) => (
              <Line key={says}>
                <span data-wide>{says}</span>
              </Line>
            ))}
            {policies > 0 && (
              <Line>
                <span data-wide>{policies === 1 ? "A policy of an IAM user, group or role names it" : `${policies} policies of IAM users, groups and roles name it`}</span>
              </Line>
            )}
          </Lines>
        </Setting>
      )}
      <KeysThatCan name="roll's own keys and agents that open private files" />
    </>
  );
}

function Addresses({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { change } = useChange(kept);
  const cdn = b.cdn?.enabled ? b.cdn : null;
  const open = openness(b) !== "private";
  const site = b.website;
  const rows = (
    [
      open && ["Public files", b.public_url ?? b.url],
      ["S3", b.endpoint],
      ["This bucket in S3", b.url],
      b.virtual_host_url && ["The same, by its name", b.virtual_host_url],
      open && b.api_public_url && ["Pictures in other sizes", b.api_public_url],
    ] as (readonly [string, string] | false | null)[]
  ).filter((r): r is readonly [string, string] => !!r);
  const setSite = (index_document: string, error_document: string | null, say: string) => void change({ website: { index_document, error_document } }, say);
  return (
    <>
      <Setting>
        <Lines>
          {rows.map(([name, url]) => (
            <Line key={name}>
              <span>{name}</span>
              <span className="ls-gap" />
              <code data-wide title={url}>
                {url.replace(/^https?:\/\//, "")}
              </code>
              <CopyIt text={url} what={name} />
            </Line>
          ))}
          <Line>
            <span>Region</span>
            <span className="ls-gap" />
            <code>{b.region}</code>
            <CopyIt text={b.region} what="the region" />
          </Line>
        </Lines>
      </Setting>
      <Setting
        name="Cache near the reader"
        hint={cdn ? "Public files are answered from a copy close by." : "Public files can be answered from a copy close by, which is faster."}
        control={can.manage ? <Switch checked={!!cdn} aria-label="Cache near the reader" onCheckedChange={(on) => void change({ cdn: on ? { enabled: true, mode: b.cdn?.mode ?? "mutable" } : null }, on ? "Files are cached" : "Files aren't cached any more")} /> : <Is>{cdn ? "On" : "Off"}</Is>}
      />
      {cdn && (
        <Setting
          name="When a file is replaced"
          hint={cdn.mode === "mutable" ? "Its address shows the new one a moment later." : "Each version has an address of its own, so a copy never has to be thrown away."}
          control={
            can.manage ? (
              <Pick
                label="When a file is replaced"
                value={cdn.mode}
                options={[
                  ["mutable", "Same address"],
                  ["immutable", "New address"],
                ]}
                onChange={(mode) => void change({ cdn: { enabled: true, mode } }, "Saved")}
              />
            ) : (
              <Is>{cdn.mode === "mutable" ? "Same address" : "New address"}</Is>
            )
          }
        />
      )}
      <Setting
        name="Website"
        hint={
          !site ? (
            "Its files can be a website, with a first page for each folder."
          ) : site.redirect_all ? (
            `Every visit goes on to ${site.redirect_all.host_name}, as set through S3.`
          ) : b.website_url ? (
            <a className="bs-link" href={b.website_url} target="_blank" rel="noreferrer">
              {b.website_url.replace(/^https?:\/\//, "")}
              <ExternalLink />
            </a>
          ) : (
            "It's on, and this roll has no address for websites."
          )
        }
        control={can.manage ? <Switch checked={!!site} aria-label="Website" onCheckedChange={(on) => (on ? setSite("index.html", null, "The website is on") : void change({ website: null }, "The website is off"))} /> : <Is>{site ? "On" : "Off"}</Is>}
      />
      {site && !site.redirect_all && (
        <>
          <Setting name="First page" hint="Shown for a folder." control={can.manage ? <TextField name="First page" value={site.index_document ?? ""} placeholder="index.html" wrong={(v) => (indexDocumentError(v) ? "A file's name, as index.html" : undefined)} save={(v) => setSite(v, site.error_document, "Saved")} /> : <Is>{site.index_document}</Is>} />
          <Setting name="Page for what isn't there" control={can.manage ? <TextField name="Page for what isn't there" value={site.error_document ?? ""} placeholder="A plain one" save={(v) => setSite(site.index_document ?? "index.html", v || null, "Saved")} /> : <Is>{site.error_document ?? "A plain one"}</Is>} />
          {(site.routing_rules.length > 0 || !open) && (
            <Setting hint={[!open && "It shows only files anyone may open, and there are none.", site.routing_rules.length > 0 && `It sends some addresses on, by ${some(site.routing_rules.length, "rule")} set through S3.`].filter(Boolean).join(" ")} />
          )}
        </>
      )}
    </>
  );
}

function About({ kept }: { kept: Kept }) {
  const { bucket: b } = useHere();
  const { can } = useOpenCard();
  const { change } = useChange(kept);
  const tags = Object.entries(b.tags ?? {});
  const split = (v: string): [string, string] => (v.includes("=") ? [v.slice(0, v.indexOf("=")).trim(), v.slice(v.indexOf("=") + 1).trim()] : [v, ""]);
  return (
    <>
      <Setting>
        <Lines>
          <Line>
            <span>Made</span>
            <span className="ls-gap" />
            <b>{moment(b.created_at)}</b>
          </Line>
          {b.parent && (
            <Line>
              <span>Branch of</span>
              <span className="ls-gap" />
              <b data-wide>{`${b.parent.name}, as it was ${moment(b.parent.at)}`}</b>
            </Line>
          )}
          <Line>
            <span>ID</span>
            <span className="ls-gap" />
            <code>{b.id}</code>
            <CopyIt text={b.id} what="the ID" />
          </Line>
        </Lines>
      </Setting>
      {(tags.length > 0 || can.manage) && (
        <Setting name="Tags" hint={tags.length ? undefined : "Words of your own, for a policy or a tool that sorts buckets by them."}>
          {tags.length > 0 && (
            <Lines>
              {tags.map(([k, v]) => (
                <Line key={k} label={"Take off " + k} remove={can.manage ? () => void change({ tags: Object.fromEntries(tags.filter(([o]) => o !== k)) }, `${k} taken off`) : undefined}>
                  <b data-wide>{k}</b>
                  <span className="ls-gap" />
                  <span data-wide>{v}</span>
                </Line>
              ))}
            </Lines>
          )}
          {can.manage && tags.length < 50 && (
            <AddLine
              hint="team=shop"
              check={(v) => bucketTagsError([...tags, split(v)])?.replace(/\.$/, "") ?? undefined}
              add={(v) => {
                const [k, value] = split(v);
                void change({ tags: { ...b.tags, [k]: value } }, `${k} added`);
              }}
            >
              Add a tag
            </AddLine>
          )}
        </Setting>
      )}
    </>
  );
}

function Delete() {
  const { main, bucket: b, again } = useHere();
  const { card, close, remove, usedBy } = useOpenCard();
  const { go } = usePageAddress();
  const runs = useRunsRoll();
  const { keys = [], others = 0, policies = 0 } = useKeys(b.name).value ?? {};
  const own = b.id === main.id;
  const and = new Intl.ListFormat("en-US");
  const list = (names: string[]) => and.format(names.length > 4 ? [...names.slice(0, 3), `${names.length - 3} more`] : names);
  if (b.branches.length)
    return (
      <Setting
        name={`Delete ${b.name}`}
        hint={
          <>
            {and.formatToParts(b.branches).map(({ type, value }, i) =>
              type === "element" ? (
                <button key={i} type="button" className="bx-inline" onClick={() => go({ branch: value })}>
                  {value}
                </button>
              ) : (
                value
              ),
            )}{" "}
            {b.branches.length === 1 ? "is a branch of it and reads" : "are branches of it and read"} its files. Delete {b.branches.length === 1 ? "that" : "those"} first.
          </>
        }
      />
    );
  const points = b.access_points ?? [];
  const doors = points.flatMap((p) => [p.name, ...p.object_lambda]);
  const what = [b.objects > 0 && some(b.objects, "file"), b.versions > 0 && some(b.versions, "older version")].filter(Boolean).join(" and ");
  /** Who else notices, and what happens to them. */
  const notice: [who: ReactNode, then: string][] = [];
  const s = (n: number, one: string, more: string) => (n === 1 ? one : more);
  if (own && usedBy.length) notice.push([list(usedBy.map((u) => u.name)), b.objects ? `can't read ${s(usedBy.length, "its", "their")} files any more` : "can't use it any more"]);
  if (doors.length) notice.push([`Access point${s(doors.length, "", "s")} ${and.format(doors.length > 12 ? [...doors.slice(0, 11), `${doors.length - 11} more`] : doors)}`, s(doors.length, "is deleted too", "are deleted too")]);
  if (keys.length) notice.push([`Key${s(keys.length, "", "s")} ${list(keys.map((k) => k.name))}`, s(keys.length, "stops working", "stop working")]);
  if (others) notice.push([`${some(others, "key")} for several buckets`, `${s(others, "keeps", "keep")} working for the other buckets`]);
  const names = s(policies, "A policy that names it", `${policies} policies that name it`);
  // Which one isn't said, only how many, so it leads to the page that has them all.
  if (policies) notice.push([runs ? <Link href="/dashboard/storage/-/iam#policies" className="bx-inline">{names}</Link> : names, `would also apply to a new bucket called ${b.name}`]);
  return (
    <DeleteForGood
      name={b.name}
      what={own ? "bucket" : "branch"}
      says={
        <>
          {what ? `Deletes ${what}, ${formatBytes(keeps(b))}.` : own ? "It's empty." : "Nothing in it is its own yet."}
          {b.parent && ` ${b.parent.name} keeps all of its files.`}
        </>
      }
      also={
        notice.length > 0 && (
          <span className="bs-goes">
            {notice.map(([who, then], i) => (
              <span key={i}>
                <b>{who}</b> <span>{then}</span>
              </span>
            ))}
          </span>
        )
      }
      done={async () => {
        await asked(storageApi.deleteBucket(b.name, b.objects > 0 || b.versions > 0, points));
        if (!own) {
          const from = b.parent && b.parent.id !== main.id ? b.parent.name : null;
          go({ branch: from, place: null, item: null });
          return again();
        }
        close();
        // Its card stands for nothing now. The canvas takes it off its own way where this person may.
        if (remove) remove();
        else workspace.forget("bucket", card.ref);
      }}
    />
  );
}
