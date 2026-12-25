import { memo, useCallback, useDeferredValue, useEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { ChevronRight, ClipboardPaste, Copy, Ellipsis, Eye, EyeOff, FileText, Lock, Plus, Search, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, toEnv } from "@/lib/apps-api";
import { useDraft, useLeaveGuard } from "@/lib/drafts";
import { noticeFailed, showNotice } from "@/lib/notice";
import { keyTaken } from "@/lib/opened";
import { toDo } from "@/lib/reauth";
import { useCopies } from "../here";
import { Button, Heard, Say } from "../states";
import { Origin } from "../values";
import type { Desk } from "./desk";
import { isLost, useLinkNamed, whyLost } from "./links";
import { listed } from "./model";
import { Add, AsText, Bring, NONE, type New } from "./var-add";
import { Side } from "./var-side";
import { Wants } from "./var-wants";
import { OneVar, type Draft, type Drafts } from "./variable";
import { lacking, linkOf, pointsAt, runsOf, useVars, useWanted, type Run, type Var, type Vars } from "./vars";

/** What the app starts with: every name, and which environments have the same under it. */
export function Variables({ desk, find }: { desk: Desk; find: RefObject<HTMLInputElement | null> }) {
  const of = useVars(desk);
  return (
    <Heard of={of.answers} what="its variables">
      {() => <Heard of={of.envs} what="its variables">{() => <Room of={of} find={find} />}</Heard>}
    </Heard>
  );
}

function Room({ of, find }: { of: Vars; find: RefObject<HTMLInputElement | null> }) {
  const { desk, id, columns, vars } = of;
  const { asked, go } = desk;
  /** What's typed and not saved outlives the page, in memory only (lib/drafts.ts). */
  const [all, setAll] = useDraft<Record<string, Draft>>(`service:${id}:values`, () => ({}));
  const [made, setMade] = useDraft<New>(`service:${id}:new`, () => NONE);
  const [text, setText] = useDraft<Record<string, string>>(`service:${id}:text`, () => ({}));
  /** The keys its last deploy failed without, by environment and name. */
  const [filled, setFilled] = useDraft<Record<string, string>>(`service:${id}:wanted`, () => ({}));
  const [edit, setEdit] = useState<string>();
  // A folder that's being deployed had a .env: it's pasted here, and saved when somebody says so.
  const { handed, handEnv } = desk;
  useEffect(() => {
    if (handed === undefined) return;
    handEnv(undefined);
    const put = () => setMade({ ...NONE, text: handed, into: [desk.app.name] });
    if (!made.value && !made.text) put();
    else void confirmAction("You typed a variable here and didn't save it. The .env takes its place.", { action: "Use the .env" }).then((yes) => yes && put());
  }, [handed]); // eslint-disable-line react-hooks/exhaustive-deps -- once for each
  const drafts = useMemo<Drafts>(() => ({ all, set: (key, d) => setAll(({ [key]: _, ...rest }) => (d ? { ...rest, [key]: d } : rest)) }), [all, setAll]);
  const unsaved = new Set(Object.entries(all).filter(([, d]) => d.value).map(([k]) => k.slice(0, k.lastIndexOf("@"))));
  const wanted = useWanted(of);
  const ask = Object.fromEntries(wanted.missing.map((name) => [name, filled[`${desk.app.name}/${name}`] ?? ""]));
  useLeaveGuard(unsaved.size > 0 || !!made.value || !!made.text || Object.keys(text).length > 0 || Object.values(ask).some(Boolean));

  const pick = useCallback(
    (name: string, env?: string) => {
      setEdit(env);
      go({ item: !env && asked.item === name ? null : name, add: null }, !!asked.item || !!asked.add);
    },
    [asked.item, asked.add, go],
  );
  const close = useCallback(() => {
    setEdit(undefined);
    go({ item: null, add: null }, true);
  }, [go]);
  // Another place takes `item` out of the address. Back here, what was open is open again, with what was typed in it.
  const left = useRef<{ item?: string; add?: string }>({});
  useEffect(() => {
    const { item, add } = left.current;
    if ((item || add) && !asked.item && !asked.add) go({ item, add }, true);
  }, []); // eslint-disable-line react-hooks/exhaustive-deps -- when it's shown again, and only then
  useEffect(() => void (left.current = { item: asked.item, add: asked.add }), [asked.item, asked.add]);

  const add = (what: string) => (setEdit(undefined), go({ add: what, item: null }, !!asked.item || !!asked.add));

  const may = columns.some((c) => c.rights.deploy);
  const here = columns.find((c) => c.slug === desk.app.name) ?? columns.at(-1);
  const from = asked.add?.startsWith("from-") ? columns.find((c) => c.slug === asked.add!.slice(5) && c.rights.values) : undefined;
  const v = vars.find((x) => x.name === asked.item);
  const adding = asked.add && may && here ? (from && here.rights.deploy && from !== here ? "from" : asked.add === "text" && here.rights.deploy ? "text" : "one") : undefined;
  const beside = adding ? "add" : v ? "item" : "rest";

  // Escape closes what's beside the list before it closes the page.
  const place = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (beside === "rest") return;
    const key = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape" || keyTaken(e) || !place.current?.offsetParent) return;
      e.preventDefault();
      close();
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, [beside, close]);

  return (
    <div className="ap-two ap-vars" data-beside={beside} ref={place}>
      <List of={of} may={may} find={find} pick={pick} add={add} unsaved={unsaved} waiting={!!made.value || !!made.text} asks={wanted.missing}>
        <Wants key={desk.app.name} of={of} wanted={wanted} auto={beside === "rest"} typed={ask} set={(change) => setFilled((was) => ({ ...was, ...Object.fromEntries(Object.entries(change).map(([name, value]) => [`${desk.app.name}/${name}`, value])) }))} />
      </List>
      <aside className="ap-aside" aria-label={v ? v.name : "Beside the list"}>
        {adding === "from" ? (
          <Bring key={from!.slug + here!.slug} of={of} from={from!} to={here!} close={close} />
        ) : adding === "text" ? (
          <AsText key={here!.slug} of={of} at={here!} text={text[here!.slug]} setText={(t) => setText(({ [here!.slug]: _, ...rest }) => (t === undefined ? rest : { ...rest, [here!.slug]: t }))} close={close} />
        ) : adding ? (
          <Add of={of} now={made} set={setMade} close={close} />
        ) : v ? (
          <OneVar key={v.name} of={of} v={v} drafts={drafts} editing={edit} edit={setEdit} close={close} />
        ) : (
          <Side of={of} pick={pick} but={wanted.done ? wanted.at?.slug : undefined} />
        )}
      </aside>
    </div>
  );
}

type Named = ReturnType<typeof useLinkNamed>;
type Pick = (name: string, env?: string) => void;
/** One value as a bar over the environments that share it; a gap where there's none. */
function Bar({ v, run: { envs, cell }, of, named, pick }: { v: Var; run: Run; of: Vars; named: Named; pick: Pick }) {
  const where = listed(envs.map((e) => e.name));
  const style = { gridColumn: "span " + envs.length };
  if (cell === undefined)
    return (
      <span className="sk-blank" style={style} title={`You can't see what's in ${where}`}>
        <Lock aria-label={`You can't see what's in ${where}`} />
      </span>
    );
  if (!cell) {
    const may = v.from === "own" ? envs.find((e) => e.rights.deploy) : undefined;
    return (
      <button type="button"
        className="sk-gap"
        style={style}
        disabled={!may}
        title={may ? `Add it in ${where}` : `Not set in ${where}`}
        onClick={(e) => {
          e.stopPropagation();
          pick(v.name, may!.slug);
        }}
      >
        <span>Not set</span>
        {may && <Plus />}
      </button>
    );
  }
  const link = cell.source === "link" ? linkOf(of, v.name) : undefined;
  const point = cell.reference !== undefined ? pointsAt(cell.reference) : undefined;
  const says = link
    ? isLost(link) ? whyLost(of.service) : `${where}: from ${named(link)}`
    : cell.source === "roll"
      ? "roll sets it at every deploy"
      : cell.sealed
        ? `Sealed in ${where}: the app runs with it, nobody can open it`
        : cell.reference !== undefined
          ? `${where}: ${cell.reference}`
          : v.from === "secret"
            ? `${where}: from the project's Secrets`
            : envs.length > 1
              ? `The same value in ${where}`
              : `Set in ${where}`;
  return (
    <span className="sk-bar" style={style} title={cell.file ? `${says}. The app finds it at ${cell.file}` : says}>
      {link ? (
        <>
          <Origin kind={link.kind} />
          <b data-lost={isLost(link) || undefined}>{named(link)}</b>
        </>
      ) : point?.service ? (
        <>
          <Origin kind="service" />
          <b>{point.service}</b>
        </>
      ) : (
        <>
          {cell.sealed && <Lock width={11} height={11} />}
          <span>{point ? `Same as ${point.name}` : cell.reference !== undefined ? "Put together" : cell.sealed ? "Sealed" : cell.source === "roll" ? "Set by roll" : v.from === "secret" ? "Secrets" : !cell.masked ? "Empty" : cell.file ? "A file" : envs.length > 1 ? (envs.length === of.columns.length ? "Same everywhere" : `Same in ${envs.length}`) : "Set"}</span>
        </>
      )}
    </span>
  );
}

const Row = memo(function Row({ v, of, open, unsaved, named, pick }: { v: Var; of: Vars; open: boolean; unsaved: boolean; named: Named; pick: Pick }) {
  const { values } = of.all;
  const value = values && Object.hasOwn(values, v.name) ? values[v.name] : "";
  return (
    <div className="sk-row pressable" role="row" data-id={v.name} data-open={open || undefined} onClick={() => pick(v.name)}>
      <span role="cell" className="sk-cell">
        <button type="button" className="sk-name" aria-expanded={open}>
          <code title={v.name}>{v.name}</code>
          {unsaved && <small className="ap-unsaved">Not saved</small>}
        </button>
      </span>
      {runsOf(v, of).map((run) => (
        <Bar key={run.envs[0].slug} v={v} run={run} of={of} named={named} pick={pick} />
      ))}
      {value && (
        <code role="cell" className="ap-opened" onClick={(e) => e.stopPropagation()}>
          {value}
        </code>
      )}
    </div>
  );
});

const groups = [
  ["link", "From what it uses"],
  ["secret", "From the project's Secrets"],
  ["roll", "Set by roll"],
] as const;

function List({ of, may, find, pick, add, unsaved, waiting, asks, children }: { of: Vars; may: boolean; find: RefObject<HTMLInputElement | null>; pick: Pick; add: (what: string) => void; unsaved: ReadonlySet<string>; /** One that's being added and isn't saved. */ waiting: boolean; /** What's asked for above the names, out of the way while somebody looks for another one. */ asks: readonly string[]; children: ReactNode }) {
  const { vars, columns, all, desk } = of;
  const { app, asked, go } = desk;
  const named = useLinkNamed();
  const [query, setQuery] = useState("");
  const [gaps, setGaps] = useState(false);
  const [unfolded, unfold] = useState<Readonly<Record<string, boolean>>>({});
  const body = useRef<HTMLDivElement>(null);
  const open = asked.item ?? "";
  const text = useDeferredValue(query).trim().toLowerCase();
  const searching = !!text || gaps;
  const gone = useMemo(() => vars.filter(lacking), [vars]);
  const fits = useCallback((name: string) => text.split(/\s+/).every((w) => name.toLowerCase().includes(w)), [text]);
  const shown = useMemo(() => (gaps ? gone : vars).filter((v) => fits(v.name)), [gaps, gone, vars, fits]);
  const above = !searching || (!gaps && asks.some(fits));
  const own = vars.filter((v) => v.from === "own");
  const row = (v: Var) => <Row key={v.name} v={v} of={of} open={open === v.name} unsaved={unsaved.has(v.name)} named={named} pick={pick} />;
  const here = columns.find((c) => c.slug === app.name);
  const others = columns.filter((c) => c !== here && c.rights.values);

  // Up and down go through the list, and what's beside it follows.
  const keys = (e: KeyboardEvent) => {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    const rows = [...body.current!.querySelectorAll<HTMLElement>(".sk-name")];
    const to = rows[rows.findIndex((r) => r === document.activeElement) + (e.key === "ArrowDown" ? 1 : -1)];
    if (!to) return;
    e.preventDefault();
    to.focus({ preventScroll: true });
    const line = to.closest<HTMLElement>(".sk-row, .sk-folder")!;
    line.scrollIntoView({ block: "nearest" });
    if (line.dataset.id && open) pick(line.dataset.id);
  };
  const copies = useCopies(`${app.id} ${app.name}`);
  const copyAll = () =>
    void copies(toDo(`Copy ${here!.name}'s variables`, () => appsApi.reveal(app.id, app.name)).then((all) => toEnv(Object.fromEntries(own.filter((v) => Object.hasOwn(all, v.name)).map((v) => [v.name, all[v.name]]))))).then(
      (did) => did && showNotice({ text: `Copied ${here!.name}'s variables. The clipboard is emptied after 90 seconds` }),
      (e) => noticeFailed("Couldn't copy them", e),
    );

  return (
    <section className="sk-list" aria-label="All variables" onKeyDown={keys}>
      <div className="sk-tools">
        <label className="sk-find">
          <Search />
          <input
            ref={find}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={`Find in ${vars.length}`}
            aria-label="Find a variable"
            spellCheck={false}
            autoComplete="off"
            onKeyDown={(e) => {
              if (e.key !== "Escape") return;
              // The first takes the words away, the next leaves the field.
              e.preventDefault();
              if (query) setQuery("");
              else e.currentTarget.blur();
            }}
          />
          {query ? (
            <button type="button" onClick={() => setQuery("")} aria-label="Clear">
              <X />
            </button>
          ) : (
            <kbd>/</kbd>
          )}
        </label>
        {gone.length > 0 && columns.length > 1 && (
          <button type="button" className="sk-button ap-gaps" aria-pressed={gaps} onClick={() => setGaps(!gaps)}>
            Not everywhere <small>{gone.length}</small>
          </button>
        )}
        <span className="sk-end" />
        {(may || here?.rights.values) && (
          <Menu>
            <MenuTrigger className="sk-button sk-icon" aria-label="More for all of them">
              <Ellipsis />
            </MenuTrigger>
            <MenuPopup align="end">
              {may && (
                <MenuItem onClick={() => add("paste")}>
                  <ClipboardPaste />
                  Paste a .env
                </MenuItem>
              )}
              {here?.rights.deploy && own.length > 0 && (
                <MenuItem onClick={() => add("text")}>
                  <FileText />
                  Edit {here.name} as a .env
                </MenuItem>
              )}
              {here?.rights.deploy &&
                others.map((c) => (
                  <MenuItem key={c.slug} onClick={() => add("from-" + c.slug)}>
                    <Copy />
                    Bring over from {c.name}
                  </MenuItem>
                ))}
              {may && here?.rights.values && vars.length > 0 && <MenuSeparator />}
              {here?.rights.values && vars.some((v) => v.cells[here.slug] && !v.cells[here.slug]!.sealed) && (
                <MenuItem onClick={all.values ? all.hide : () => void all.show()}>
                  {all.values ? <EyeOff /> : <Eye />}
                  {all.values ? "Hide them again" : `Show all in ${here.name}`}
                </MenuItem>
              )}
              {here?.rights.values && own.length > 0 && (
                <MenuItem onClick={copyAll}>
                  <Copy />
                  Copy {here.name} as a .env
                </MenuItem>
              )}
            </MenuPopup>
          </Menu>
        )}
        {may && (
          <button type="button" className="sk-button sk-outline" aria-pressed={!!asked.add} onClick={() => add("one")}>
            <Plus />
            Add
            {waiting && <small className="ap-unsaved">not saved</small>}
          </button>
        )}
      </div>
      {here && all.values && (
        <p className="ap-said" role="status">
          {here.name}'s values are shown, and opening them is recorded.<button type="button" onClick={all.hide}>Hide them</button>
        </p>
      )}
      <div hidden={!above}>{children}</div>
      <div className="sk-table" role="table" aria-label="Variables by environment" style={{ "--envs": columns.length } as CSSProperties} ref={body}>
        <div className="sk-columns" role="row">
          <span role="columnheader">Name</span>
          {columns.map((c) => (
            <span key={c.slug} role="columnheader" data-asked={(columns.length > 1 && c.slug === app.name) || undefined}>
              {columns.length > 1 ? (
                <button type="button" title={`Show ${c.name} on this page`} onClick={() => go({ env: c.slug === desk.main ? null : c.slug })}>
                  {c.name}
                </button>
              ) : (
                <span>{c.name}</span>
              )}
              {!c.rights.deploy && <Lock aria-label="You can't change it" />}
            </span>
          ))}
        </div>
        {searching ? (
          shown.map(row)
        ) : (
          <>
            {own.length ? (
              own.map(row)
            ) : (
              <Say title="None of its own yet" action={may && <Button onClick={() => add("paste")}>Paste a .env</Button>}>
                {may ? "What you add here, the app finds in its environment." : "An admin can add them."}
              </Say>
            )}
            {groups.map(([from, title]) => {
              const inside = vars.filter((v) => v.from === from);
              if (!inside.length) return null;
              const shut = !(unfolded[from] ?? (!!all.values || inside.some((v) => v.name === open)));
              return (
                <div key={from} className="sk-under" role="rowgroup">
                  <div className="sk-folder">
                    <span className="sk-cell">
                      <button type="button" className="sk-name" aria-expanded={!shut} onClick={() => unfold({ ...unfolded, [from]: shut })}>
                        <ChevronRight />
                        <b>{title}</b>
                        <small>{inside.length}</small>
                      </button>
                    </span>
                  </div>
                  {!shut && inside.map(row)}
                </div>
              );
            })}
          </>
        )}
        {searching && !shown.length && !above && <p className="sk-none">Nothing matches{query && ` “${query}”`}</p>}
      </div>
    </section>
  );
}
