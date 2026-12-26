import { lazy, Suspense, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronDown, ChevronRight, CloudDownload, Ellipsis, FileUp, Files, FlaskConical, Layers, ListPlus, Plus, RotateCw, TextSearch, Trash2 } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { confirmAction } from "@/components/confirm-dialog";
import { useDraft } from "@/lib/drafts";
import { formatCount } from "@/lib/format-count";
import { esJson, indexPath, type SearchIndex } from "@/lib/search-api";
import { usePageAddress } from "../address";
import { Bar } from "../nosql/bar";
import { inWords } from "../nosql/data";
import { Folded, Pick } from "../settings";
import { Button, Heard, Lost, Say } from "../states";
import { Asleep } from "./asleep";
import { BranchMenu } from "./branch-menu";
import { farOf, stateOf, under, useRun } from "./copying";
import { calledIn, useIndexes, useMade, useSearch, why } from "./data";
import { Documents } from "./documents-view";
import { useJob } from "./file";
import { documents, IndexList, keyOf } from "./index-list";
import { IndexMade } from "./index-made";
import { gathered, inOrder, type Held, type Order } from "./indexes";
import { madeOf } from "./made";
import { NewIndex } from "./new-index";
import { Templates } from "./templates";
import { TryText } from "./try-text";
import { forgetDocuments } from "./unsaved";
import { cutsOf } from "./cut";
import "../nosql/tables.css";
import "./indexes.css";
import "./filling.css";

const FromFile = lazy(() => import("./file-new").then((m) => ({ default: m.FromFile })));
const FromElsewhere = lazy(() => import("./copy-new").then((m) => ({ default: m.FromElsewhere })));
const Samples = lazy(() => import("./samples").then((m) => ({ default: m.Samples })));

const ORDERS: readonly (readonly [Order, string])[] = [["size", "Largest first"], ["docs", "Most documents first"], ["name", "By name"]];
const MAKES = {
  index: { name: "New index", icon: ListPlus, admin: false },
  file: { name: "From a file", icon: FileUp, admin: false },
  copy: { name: "From another service", icon: CloudDownload, admin: true },
  sample: { name: "Sample data", icon: FlaskConical, admin: true },
} as const;
type Make = keyof typeof MAKES;
const isMake = (v: string | undefined): v is Make => !!v && Object.hasOwn(MAKES, v);

/** Which of them somebody may start: copying from elsewhere and the samples go through what's an admin's. */
function useMakes() {
  const { can } = useSearch();
  return (Object.keys(MAKES) as Make[]).filter((m) => can.change && (!MAKES[m].admin || (can.manage && can.contents)));
}

/** A branch's indexes. Names and sizes first, then what one is made of; documents only on a press, never because of a link. */
export function Indexes() {
  const { cluster: c, all } = useSearch();
  const { asked, go } = usePageAddress();
  const heard = useIndexes(c);
  const makes = useMakes();
  const every = useMemo(() => heard.value && gathered(heard.value), [heard.value]);
  // What came from a file or from elsewhere is in the list as soon as it's here.
  const job = useJob(c.id);
  const run = useRun(c.id);
  const came = Number(!!job && job.state !== "running") + (run?.rows.filter((r) => stateOf(r) === "done").length ?? 0);
  const before = useRef(came);
  const again = useRef(heard.again);
  again.current = heard.again;
  useEffect(() => {
    if (came > before.current) again.current().catch(() => {});
    before.current = came;
  }, [came]);
  if (!every && c.status.state !== "loaded")
    return (
      <Shell>
        <Asleep>Its indexes can be read while it&apos;s awake.</Asleep>
      </Shell>
    );
  return (
    <Heard of={{ ...heard, value: every }} what="its indexes">
      {(held) => {
        const making = asked.make;
        if (isMake(making) && makes.includes(making)) return <Making what={making} raw={heard.value!} again={heard.again} />;
        // A data stream's own indexes lead to it.
        const h = held.find((h) => h.name === asked.index) ?? held.find((h) => h.parts.some((p) => p.index === asked.index));
        if (h) return <One key={c.id + keyOf(h)} of={h} among={h.system ? held : held.filter((o) => !o.system)} again={heard.again} />;
        const lost = asked.index && <Lost clear={() => go({ index: null }, true)}>{`${calledIn(all, c)} has no such index. These are the ones it has.`}</Lost>;
        if (held.some((o) => !o.system)) return <All of={held} lost={lost} />;
        return (
          <Shell>
            {lost}
            <Say
              title="No indexes yet"
              action={
                makes.length > 0 && (
                  <div className="se-starts">
                    {makes.map((m) => (
                      <Start key={m} what={m} main={m === "index"} />
                    ))}
                  </div>
                )
              }
            >
              The first document your app writes makes one.
            </Say>
          </Shell>
        );
      }}
    </Heard>
  );
}

function Start({ what, main }: { what: Make; main: boolean }) {
  const { go } = usePageAddress();
  const { name, icon: Icon } = MAKES[what];
  return (
    <Button data-main={main || undefined} onClick={() => go({ make: what })}>
      <Icon />
      {name}
    </Button>
  );
}

/** Before an index is open: which branch, and what's in it. */
const Shell = ({ controls, children }: { controls?: ReactNode; children: ReactNode }) => (
  <div className="ns-place">
    <Bar>
      <BranchMenu />
      {controls}
    </Bar>
    <UnderWay />
    {children}
  </div>
);

/** What's on its way into the branch, begun here and going on by itself. */
function UnderWay() {
  const { cluster: c } = useSearch();
  const { go } = usePageAddress();
  const job = useJob(c.id);
  const run = useRun(c.id);
  const left = under(run).length;
  const all: [Make, string, number | undefined][] = [];
  if (job?.state === "running") all.push(["file", `${job.file} is on its way into ${job.index}`, job.read / job.size]);
  else if (job && !job.seen) all.push(["file", job.wrong ? `${job.file} stopped on its way into ${job.index}` : job.failed ? `${formatCount(job.failed)} documents of ${job.file} were refused` : `${job.file} is in ${job.index}`, undefined]);
  if (left) all.push(["copy", `${left} ${left === 1 ? "index is" : "indexes are"} on ${left === 1 ? "its" : "their"} way from ${run!.from}`, farOf(run!.rows) ?? 0]);
  else if (run && !run.seen) {
    const not = run.rows.filter((r) => stateOf(r) !== "done").length;
    all.push(["copy", not ? `${not} of ${run.rows.length} didn't come from ${run.from}` : `Everything came from ${run.from}`, undefined]);
  }
  return all.map(([make, says, far]) => (
    <button key={make} className="se-under-way" onClick={() => go({ make })}>
      <span>{says}</span>
      {far !== undefined && (
        <span className="se-far">
          <i style={{ transform: `scaleX(${far})` }} />
        </span>
      )}
      <ChevronRight size={14} />
    </button>
  ));
}

function All({ of: held, lost }: { of: readonly Held[]; lost: ReactNode }) {
  const { go } = usePageAddress();
  const { can } = useSearch();
  const makes = useMakes();
  const [by, order] = useDraft<Order>("search:order", () => "size");
  const [whose, only] = useState<"own" | "system">("own");
  const shown = useMemo(() => inOrder(held.filter((h) => h.system === (whose === "system")), by), [held, whose, by]);
  return (
    <Shell
      controls={
        <div className="ns-end">
          {held.some((h) => h.system) && <Pick plain label="Whose" value={whose} onChange={only} options={[["own", "Your indexes"], ["system", "The cluster's own"]]} />}
          <Pick plain label="Order" value={by} onChange={order} options={ORDERS} />
          {makes.length > 0 && (
            <Menu>
              <MenuTrigger className="rp-place">
                <Plus />
                <span>New</span>
              </MenuTrigger>
              <MenuPopup align="end">
                {makes.map((m) => {
                  const { name, icon: Icon } = MAKES[m];
                  return (
                    <MenuItem key={m} onClick={() => go({ make: m })}>
                      <Icon />
                      {name}
                    </MenuItem>
                  );
                })}
              </MenuPopup>
            </Menu>
          )}
        </div>
      }
    >
      {lost}
      <IndexList key={whose} indexes={shown} by={by} pick={(h) => go({ index: h.name })}>
        {(has) =>
          !has &&
          whose === "own" &&
          can.manage &&
          can.contents && (
            <div data-other="" className="se-under">
              <Folded title="Templates" says="What new indexes get by their name">
                <Templates />
              </Folded>
            </div>
          )
        }
      </IndexList>
    </Shell>
  );
}

/** One of the ways to fill it. */
function Making({ what, raw, again }: { what: Make; raw: readonly SearchIndex[]; again: () => Promise<void> }) {
  const { again: heard } = useSearch();
  const { asked, go } = usePageAddress();
  const existing = useMemo(() => [...new Set([...raw.map((i) => i.index), ...gathered(raw).map((h) => h.name)])], [raw]);
  const changed = async () => void (await Promise.all([again(), heard()]));
  const open = async (index: string) => {
    await changed();
    go({ make: null, item: null, index }, true);
  };
  return (
    <div className="ns-place">
      <Bar>
        <BranchMenu />
        <button className="rp-place" onClick={() => go({ make: null, item: null })}>
          Indexes
        </button>
        <span className="ns-slash">/</span>
        {what === "copy" && asked.item ? (
          <button className="rp-place" onClick={() => go({ item: null })}>
            {MAKES[what].name}
          </button>
        ) : (
          <strong className="se-here">{MAKES[what].name}</strong>
        )}
      </Bar>
      {what === "index" ? (
        <div className="se-making">
          <NewIndex taken={existing} made={open} />
        </div>
      ) : (
        <Suspense fallback={null}>
          {what === "file" && <FromFile taken={existing} open={(index) => void open(index)} />}
          {what === "copy" && <FromElsewhere kind={asked.item} choose={(item) => go({ item })} taken={existing} open={(index) => void open(index)} />}
          {what === "sample" && <Samples names={existing} changed={changed} open={(index) => void open(index)} />}
        </Suspense>
      )}
    </div>
  );
}

function One({ of: h, among, again }: { of: Held; among: readonly Held[]; again: () => Promise<void> }) {
  const { cluster: c, can, all, again: heard } = useSearch();
  const { asked, go } = usePageAddress();
  const [picking, choose] = useState(false);
  /** Somebody pressed for its documents. It isn't in the address: a link never opens them. */
  const [docs, show] = useState(false);
  const [wrong, say] = useState("");
  const listed = useMemo(() => inOrder(among, "size"), [among]);
  const made = useMade(c, h.name);
  const parsed = useMemo(() => (made.value ? madeOf(made.value) : undefined), [made.value]);
  // The fields a text can be tried in. Trying one asks the engine, so only while it's awake.
  const fields = useMemo(() => (made.value ? cutsOf(made.value, parsed?.names.at(-1)).fields.map((f) => f.name) : []), [made.value, parsed]);
  const tries = c.status.state === "loaded" && fields.length > 0 && !docs;
  const attempt = (field: string | null) => go({ item: field }, !!asked.item);
  const Icon = h.stream ? Layers : Files;
  const act = async (run: () => Promise<unknown>) => {
    say("");
    try {
      await run();
      await Promise.all([again(), heard()]);
      return true;
    } catch (e) {
      return say(why(e)), false;
    }
  };
  const remove = async () => {
    const back = c.history_window_s ? ` For ${inWords(c.history_window_s)}, ${calledIn(all, c)} can still go back to before it.` : "";
    if (!(await confirmAction(`Delete ${h.name}? ${h.docs ? `Its ${documents(h.docs)} ${h.docs === 1 ? "goes" : "go"} with it.` : "It's empty."} Branches made before now keep theirs.${back}`, { action: "Delete", danger: true, word: h.name }))) return;
    if (await act(() => esJson(c.id, "DELETE", h.stream ? `/_data_stream/${encodeURIComponent(h.name)}` : indexPath(h.name)))) (forgetDocuments(c.id, h.name), go({ index: null }, true));
  };
  // A data stream is taken away through what's an admin's.
  const removes = can.manage && !h.system && (!h.stream || can.contents);
  return (
    <div className="ns-place">
      <Bar>
        <BranchMenu />
        <button className="rp-place" onClick={() => go({ index: null, item: null })}>
          Indexes
        </button>
        <span className="ns-slash">/</span>
        <Popover open={picking} onOpenChange={choose}>
          <PopoverTrigger className="rp-place ns-table" aria-label={"Index " + h.name}>
            <Icon />
            <span>{h.name}</span>
            <ChevronDown />
          </PopoverTrigger>
          <PopoverPopup align="start" className="ns-pick ns-pick-table">
            <IndexList
              small
              indexes={listed}
              value={h}
              pick={(to) => {
                choose(false);
                go({ index: to.name });
              }}
            />
          </PopoverPopup>
        </Popover>
        {can.contents && (
          <div className="ns-two" role="group" aria-label="Show">
            <button aria-pressed={!docs} onClick={() => show(false)}>
              Fields
            </button>
            <button aria-pressed={docs} onClick={() => show(true)}>
              Documents
            </button>
          </div>
        )}
        {(can.change || removes || tries) && (
          <div className="ns-end">
            {tries && (
              <button className="rp-place" aria-expanded={!!asked.item} title="See why a search finds a text, or doesn't" onClick={() => attempt(asked.item ? null : fields[0])}>
                <TextSearch />
                <span className="se-long">Try a text</span>
              </button>
            )}
            {(can.change || removes) && (<Menu>
              <MenuTrigger className="rp-place rp-more" aria-label={`More for ${h.name}`} title="More">
                <Ellipsis />
              </MenuTrigger>
              <MenuPopup align="end">
                {can.change && (
                  <MenuItem onClick={() => void act(() => esJson(c.id, "POST", `${indexPath(h.name)}/_refresh`))}>
                    <RotateCw />
                    Find what was just written
                  </MenuItem>
                )}
                {can.change && removes && <MenuSeparator />}
                {removes && (
                  <MenuItem variant="destructive" onClick={() => void remove()}>
                    <Trash2 />
                    Delete
                  </MenuItem>
                )}
              </MenuPopup>
            </Menu>)}
          </div>
        )}
      </Bar>
      {wrong && <Lost clear={() => say("")}>{wrong}</Lost>}
      {!parsed && c.status.state !== "loaded" ? (
        <Asleep>{`What ${h.name} is made of can be read while it's awake.`}</Asleep>
      ) : (
        <Heard of={{ ...made, value: parsed }} what="its fields">
          {(m) => (docs && can.contents ? <Documents of={h} made={m} /> : (
              <div className="ns-rowsof">
                <IndexMade of={h} made={m} text={made.value!} again={again} tries={(field) => (tries && fields.includes(field) ? () => attempt(field) : undefined)} />
                {tries && asked.item && <TryText made={m} text={made.value!} field={asked.item} pick={attempt} close={() => attempt(null)} />}
              </div>
            ))}
        </Heard>
      )}
    </div>
  );
}
