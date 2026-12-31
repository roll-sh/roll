import { ChevronDown, ChevronRight, CornerDownLeft, FileText, Folder, LoaderCircle, Plus, X } from "lucide-react";
import { Fragment, useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent } from "react";
import type { costSaid } from "@/lib/app-cost";
import { appLogo } from "@/lib/app-logo";
import type { RootCandidate } from "@/lib/apps-api";
import { filesSaid, type FileAccess } from "@/lib/linkable";
import type { Logo } from "@/lib/logos";
import { anyWillDo } from "@/lib/secret-names";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { KIND_LABEL, type Like, type ResourceView } from "@/lib/workspace-resources";
import type { Staged } from "@/lib/workspace-store";
import type { ImportRead } from "../../apps/import-run";
import { Face } from "../../resource/face";
import { AccessPick } from "../../resource/link-access";
import type { CardKind } from "../../resource/page";
import type { Given } from "../../resource/pasted";
import { widthOf } from "../canvas/measure";
import { few } from "../settings/words";
import type { Adding } from "./index";
import type { Choice, Turn } from "./choices";
import type { Read } from "./code";
import { stackOf, type Files, type Held, type Item, type Scope, type Takes } from "./items";
import { boxSays, takeFocus } from "./coming";
import { bucketsIn } from "./run";
import { Exact } from "../exact";
import type { Trouble } from "../trouble";

/** A store an app is joined to when it's made. Without a `ref` it's made too, or `coming`: somebody asked for it a moment ago. `oneOf`: there are several of its kind here, and one is chosen. */
export type Join = { id: string; kind: Exclude<CardKind, "secrets">; ref?: string; coming?: Staged; name: string; on: boolean; oneOf?: boolean };
/** A value the code or a file asks for. */
export type Ask = { id: string; name: string; say?: string; was: string; needed?: boolean };

const scopes: Record<Scope, [chip: string, ask: string]> = {
  code: ["App", "Find a repository, or paste a link or an image"],
  repo: ["Repository", "Find one, paste a link, or name a new one"],
  mcp: ["MCP server", "Find one, or paste its address"],
  more: ["", "Find"],
};

/** A logo beside the name it belongs to isn't read out as well. */
const Quiet = (of: Parameters<typeof Face>[0]) => (
  <span aria-hidden="true" className="contents">
    <Face {...of} />
  </span>
);
function Mark({ item, logo, size }: { item: Item; logo?: Logo; size: number }) {
  const Icon = item.icon === "file" ? FileText : item.icon === "folder" ? Folder : undefined;
  return Icon && !logo ? <Icon aria-hidden="true" size={size - 2} strokeWidth={1.5} /> : <Quiet kind={item.kind} logo={logo ?? item.logo} size={size} />;
}

/** An item's name; of a repository's or an image's, whose it is gives way first. */
function Name({ of }: { of: string }) {
  const cut = of.includes("://") ? -1 : of.lastIndexOf("/");
  return (
    <strong title={of}>
      {cut > 0 ? (
        <>
          <span className="ad-of" style={{ "--of": widthOf(of.slice(0, cut), 530) } as CSSProperties}>{of.slice(0, cut)}</span>
          <span>{of.slice(cut)}</span>
        </>
      ) : (
        of
      )}
    </strong>
  );
}

/** What can't be changed later: roll's own choice stands until another is picked. */
function Chooses({ choice, like, prefer }: { choice: Choice; like: Like; prefer: (like: Like) => void }) {
  const { fields } = choice;
  const [open, setOpen] = useState(!!fields?.of.some((f) => like[f.key]));
  const now = like[choice.key] ?? choice.is;
  return (
    <>
      <div className="ad-chips" role="radiogroup" aria-label={choice.ask}>
        <span>{choice.ask}</span>
        {choice.of.map((o) => (
          <button key={o.value} type="button" role="radio" aria-checked={o.value === now} onClick={() => prefer({ [choice.key]: o.value })}>
            {o.name}
          </button>
        ))}
        {fields && !open && (
          <button type="button" className="ad-quiet" onClick={() => setOpen(true)}>
            {fields.say}
          </button>
        )}
      </div>
      {fields && open && (
        <div className="ad-asks">
          {fields.of.map((f) => (
            <label key={f.key}>
              <span>{f.name}</span>
              <input autoComplete="off" spellCheck={false} placeholder={f.was} maxLength={64} value={like[f.key] ?? ""} onChange={(e) => prefer({ [f.key]: e.target.value || undefined })} />
            </label>
          ))}
        </div>
      )}
    </>
  );
}

/** Something it has unless it's switched off here. */
function Turns({ turn, like, prefer }: { turn: Turn; like: Like; prefer: (like: Like) => void }) {
  const on = like[turn.key] !== false;
  return (
    <div className="ad-turn">
      <button type="button" role="switch" aria-checked={on} onClick={() => prefer({ [turn.key]: on ? false : undefined })}>
        <i aria-hidden="true" />
        {turn.turn}
      </button>
      <p>{on ? turn.on : turn.off}</p>
    </div>
  );
}

export function Field(p: {
  adding: Adding;
  /** What was just made here, and lies under this. `still`: it's being made. */
  made: readonly { kind: CardKind; name: string; still: boolean }[];
  name: string;
  from?: ResourceView;
  text: string;
  type: (text: string) => void;
  /** What's typed is a secret. */
  hidden: boolean;
  paste: (text: string) => void;
  scope?: Scope;
  look: (scope: Scope | undefined) => void;
  held?: Held;
  letGo: () => void;
  given?: readonly Given[];
  unread?: readonly string[];
  /** Something was pasted or dropped, and why nothing can be made of it. */
  nothing?: string;
  takes: Takes;
  /** Something can be made of an address. */
  links: boolean;
  /** Why what was asked for by name isn't offered here. */
  missing?: string;
  /** The ways in under it all: without a name one isn't there. */
  foot: { folder: boolean; file?: string; more?: string };
  /** A folder by its name, or one file. */
  take: (folder: string, files: Files) => void;
  tiles: readonly Item[];
  /** What isn't among them because this roll doesn't run it. */
  later?: string;
  /** The tiles come first. */
  lead: boolean;
  items: readonly Item[];
  here: readonly Item[];
  waiting: boolean;
  item?: Item;
  pick: (id: string) => void;
  go: (item: Item | undefined) => void;
  busy?: { id: string; step: string };
  wrong?: { id: string } & Trouble;
  /** What roll read of the picked one's code; empty while it reads. */
  read?: Read;
  branch?: string;
  cost?: ReturnType<typeof costSaid>;
  folders: readonly RootCandidate[];
  inside: readonly string[];
  setFolders: (roots: readonly string[]) => void;
  joins: readonly Join[];
  /** What it uses that somebody else has to connect, by name. */
  apart?: readonly string[];
  turn: (id: string) => void;
  chosen: Readonly<Record<string, string>>;
  choose: (kind: string, id: string) => void;
  asks: readonly Ask[];
  asking: boolean;
  ask: () => void;
  answers: Readonly<Record<string, string>>;
  answer: (id: string, value: string) => void;
  /** Answers it with a random value. */
  makeUp: (id: string) => void;
  plan?: ImportRead;
  /** Without this of the file's. */
  leave: (name: string) => void;
  /** What of the picked one is chosen when it's made, and what's said of it so far. */
  choice?: Choice | Turn;
  like: Like;
  prefer: (like: Like) => void;
  /** On a tile: what it would be, and the way to its choices. */
  corner: (item: Item) => { says?: string; about: string; run: () => void } | undefined;
  /** What the app may do with the files of the bucket it's joined to by the picked one. Not there: there's no bucket, or nothing to choose on this server. */
  files?: { is: FileAccess; set: (to: FileAccess) => void; may: boolean; project: WorkspaceProject };
  options?: () => void;
  github?: { name: string; problem?: string; off: boolean; busy: boolean; run: () => void };
  /** GitHub didn't say which repositories there are: the list is short of them. */
  lost?: Trouble & { act: string; busy: boolean; run: () => void };
  close: () => void;
}) {
  const { adding, from, held, scope, tiles, items, here, item, busy } = p;
  const typed = p.text.trim();
  const input = useRef<HTMLInputElement>(null);
  const files = useRef<HTMLInputElement>(null);
  const folder = useRef<HTMLInputElement>(null);
  const root = useRef<HTMLDivElement>(null);
  const inline = adding.place === "inline";
  const columns = tiles.length > 12 && tiles.length < 15 ? 7 : tiles.length > 10 ? 6 : tiles.length === 8 ? 4 : Math.min(5, Math.max(tiles.length, 4));
  const rows = [...here, ...items];
  const order = p.lead ? [...tiles, ...rows] : [...rows, ...tiles];
  const tilesAt = p.lead ? 0 : rows.length;
  const at = order.findIndex((i) => i.id === item?.id);
  /** With nothing of their code to pick yet, Enter is the way to it. */
  const toGithub = !item && !!p.github && !p.github.off && !p.github.busy;
  /** The computer's window for a folder only opens from the press itself. */
  const go = (i: Item | undefined) => (i?.does.type === "folder" ? folder.current!.click() : i?.does.type === "choose" ? files.current!.click() : p.go(i));

  // In the same moment it's there: no letter goes past it.
  useLayoutEffect(() => void takeFocus(input.current), []);
  const asked = p.asking && p.asks.length > 0;
  useEffect(() => {
    root.current?.querySelector("[data-cursor]")?.scrollIntoView({ block: "nearest" });
  }, [item?.id, asked]);
  useEffect(() => {
    if (asked) root.current?.querySelector<HTMLElement>(".ad-asks input")?.focus();
  }, [asked]);
  // What went wrong with a tile is said under all of them.
  useEffect(() => {
    if (p.wrong) root.current?.querySelector(".ad-wrong")?.scrollIntoView({ block: "nearest" });
  }, [p.wrong]);

  function key(e: KeyboardEvent) {
    e.stopPropagation();
    const button = e.target instanceof HTMLButtonElement;
    const box = e.target === input.current;
    if (e.key === "Enter" && !button) {
      e.preventDefault();
      // Held, it would answer what the first press only brought up.
      if (e.repeat) return;
      const ask = root.current!.querySelector<HTMLElement>("[data-ask] button");
      if (ask) ask.focus();
      else if (toGithub) p.github!.run();
      else go(item);
    }
    if (e.key === "Escape") {
      e.preventDefault();
      if (!box && !button) input.current?.focus();
      else if (held) p.letGo();
      else if (typed) p.type("");
      else if (scope) p.look(undefined);
      else p.close();
    }
    if (!box) return;
    if (e.key === "Backspace" && !p.text) {
      if (held) p.letGo();
      else if (scope) p.look(undefined);
    }
    const inTiles = tiles.length > 0 && at >= tilesAt && at < tilesAt + tiles.length;
    const step = { ArrowDown: inTiles ? columns : 1, ArrowUp: inTiles ? -columns : -1, ArrowRight: inTiles ? 1 : 0, ArrowLeft: inTiles ? -1 : 0 }[e.key];
    if (!step || !order.length) return;
    e.preventDefault();
    let next = at + step;
    if (inTiles && e.key === "ArrowUp" && next < tilesAt) next = tilesAt - 1;
    if (inTiles && e.key === "ArrowDown" && next >= tilesAt + tiles.length) next = tilesAt + tiles.length;
    p.pick(order[Math.max(0, Math.min(order.length - 1, next))].id);
  }
  /** From a button that goes away once pressed: Enter is the box's again. */
  const back = () => document.activeElement instanceof HTMLButtonElement && input.current?.focus();
  function take(list: FileList | null) {
    const all = [...(list ?? [])];
    if (!all.length) return;
    const name = all[0].webkitRelativePath.split("/")[0];
    p.take(name, name ? all.map((file) => ({ path: file.webkitRelativePath.slice(name.length + 1), file })) : [{ path: all[0].name, file: all[0] }]);
    input.current?.focus();
  }

  const row = (i: Item) => {
    const on = i.id === item?.id;
    const making = busy?.id === i.id;
    const plan = on ? p.read?.plan : undefined;
    const reading = on && !!p.read && !plan && !p.read.wrong;
    // Several of a kind here: which one is asked, never guessed.
    const which = on ? [...new Set(p.joins.flatMap((j) => (j.oneOf ? [j.kind] : [])))] : [];
    const unsaid = which.some((kind) => !p.chosen[kind]);
    const facts = plan && [stackOf(plan), "port " + plan.port, p.branch].filter(Boolean).join(" · ");
    const bad = p.wrong?.id === i.id ? p.wrong : on ? p.read?.wrong : undefined;
    const again = bad && bad === p.read?.wrong ? p.read.again : undefined;
    const act = plan && p.inside.length > 1 ? `Deploy ${p.inside.length}` : i.act;
    const makes = on && p.plan ? p.plan.steps.flatMap((s): { id: string; kind: Join["kind"]; name: string }[] => (s.op === "make-db" ? [{ id: s.kind + s.name, kind: s.kind, name: s.name }] : s.op === "make-service" ? [{ id: s.name, kind: "service", name: s.name }] : [])) : [];
    const notes = on && p.plan ? [...bucketsIn(p.plan).map((text) => ({ text, bad: "" })), ...p.plan.steps.flatMap((s) => (s.op === "conflict" ? [{ text: s.text + ".", bad: s.service }] : s.op === "note" ? [{ text: `${s.service}: ${s.text}`, bad: "" }] : s.op === "make-service" && s.upload ? [{ text: `${s.name} needs its code: run roll up --all where this file is`, bad: "" }] : [])), ...p.plan.imp.notes.map((text) => ({ text, bad: "" }))] : [];
    const more = on && !making && !reading && (p.joins.some((j) => !j.oneOf) || !!p.apart?.length || p.folders.length > 1 || (p.folders.length === 1 && p.inside.length > 0) || !!p.options);
    // One that only has to be hard to guess is offered made up.
    const [one] = p.asks;
    const lacks = on && !making && !reading && !asked && !!one && !p.asks.every((a) => p.answers[a.id]);
    return (
      <div key={i.id} className="ad-pick" data-cursor={on || undefined}>
        <button type="button" className="ad-row" aria-disabled={reading || !!busy || undefined} onFocus={() => !busy && p.pick(i.id)} onClick={() => go(i)}>
          <Mark item={i} logo={plan ? appLogo({ source: { kind: "upload" } }, plan) : undefined} size={22} />
          <Name of={i.title} />
          {(reading || facts || i.sub) && <span className={reading ? "shimmer" : undefined}>{reading ? "Reading it" : (facts ?? i.sub)}</span>}
          <em style={{ "--least": widthOf(p.cost?.parts.at(-1) ?? "", 420) } as CSSProperties}>
            {making ? (
              <span className="ad-busy" role="status">
                {busy.step}
                <LoaderCircle size={14} className="ad-spin" />
              </span>
            ) : on ? (
              <kbd data-off={reading || (!!p.read && !plan) || unsaid || notes.some((n) => n.bad) || undefined}>
                {act}
                <CornerDownLeft size={12} />
              </kbd>
            ) : (
              i.hint
            )}
            {/* After the button, which it leaves room for: where there's too little only its last part stays, and what the code is gives way. */}
            {on && plan && p.cost && !making && (
              <span className="ad-cost" title={p.cost.more}>
                {p.cost.parts.toReversed().map((part, i) => (
                  <span key={part}>{part + (i ? "," : "")}</span>
                ))}
              </span>
            )}
          </em>
        </button>
        {bad && !making && (
          <div className="ad-wrong" role="alert">
            <p>
              <span>{bad.says}</span>
              {again && (
                <button type="button" onClick={() => (again(), back())}>
                  Try again
                </button>
              )}
            </p>
            <Exact key={bad.exact} text={bad.exact} />
          </div>
        )}
        {on && !making && !reading && p.files && (
          <div className="ad-files">
            <AccessPick value={p.files.is} set={p.files.set} may={p.files.may} project={p.files.project} />
          </div>
        )}
        {on && !making && !p.files && i.does.type === "join" && p.from && (i.kind === "bucket" || p.from.kind === "bucket") && (
          <p className="ad-note">
            <span>{i.kind === "bucket" ? filesSaid(p.from.name, i.title) : filesSaid(i.title, p.from.name)}</span>
          </p>
        )}
        {makes.length > 0 && (
          <div className="ad-chips">
            {makes.map((m) => (
              <button key={m.id} type="button" aria-pressed="true" title={`Leave ${m.name} out`} onClick={() => p.leave(m.name)}>
                <Quiet kind={m.kind} size={14} />
                {m.name}
                <X size={12} />
              </button>
            ))}
          </div>
        )}
        {notes.map((n) => (
          <p key={n.text} className={n.bad ? "ad-wrong" : "ad-note"}>
            <span>{n.text}</span>
            {n.bad && (
              <button type="button" onClick={() => p.leave(n.bad)}>
                Leave it out
              </button>
            )}
          </p>
        ))}
        {!making && which.map((kind) => (
          <div key={kind} className="ad-chips" role="radiogroup" aria-label={`Which ${KIND_LABEL[kind]}`} data-ask={!p.chosen[kind] || undefined}>
            <span>Which {KIND_LABEL[kind]}?</span>
            {p.joins.filter((j) => j.kind === kind).map((j) => (
              <button key={j.id} type="button" role="radio" aria-checked={j.on} onClick={() => p.choose(kind, j.id)}>
                <Quiet kind={kind} size={14} />
                {j.name}
              </button>
            ))}
            <button type="button" role="radio" aria-checked={p.chosen[kind] === "none"} onClick={() => p.choose(kind, "none")}>
              None
            </button>
          </div>
        ))}
        {lacks && (
          <div className="ad-chips">
            <span>
              Your app reads {p.asks.length === 1 ? <code>{one.name}</code> : `${p.asks.length} keys`}, and may not start without {p.asks.length === 1 ? "it" : "them"}
            </span>
            {p.asks.length === 1 && anyWillDo(one.name) && (
              <button type="button" aria-pressed="true" title="A random value, which nobody sees" onClick={() => (p.makeUp(one.id), back())}>
                Make one up
              </button>
            )}
            <button type="button" aria-pressed="true" title={p.asks.map((a) => a.name).join(", ")} onClick={p.ask}>
              {p.asks.length === 1 ? "Type it" : "Set them"}
            </button>
          </div>
        )}
        {on && !making && !reading && !asked && p.asks.length === 1 && !!p.answers[one.id] && (
          <div className="ad-chips">
            <span>
              <code>{one.name}</code> is set
            </span>
            <button type="button" aria-pressed="true" onClick={() => (p.answer(one.id, ""), back())}>
              Leave it out
              <X size={12} />
            </button>
          </div>
        )}
        {on && !making && p.choice && ("turn" in p.choice ? <Turns turn={p.choice} like={p.like} prefer={p.prefer} /> : <Chooses key={p.choice.key} choice={p.choice} like={p.like} prefer={p.prefer} />)}
        {reading && (
          <div className="ad-chips" aria-hidden="true">
            <i />
            <i />
          </div>
        )}
        {more && (
          <div className="ad-chips">
            {p.folders.length > 0 && (p.folders.length > 1 || p.inside.length > 0) && p.folders.slice(0, 8).map((f) => (
              <button key={f.root} type="button" aria-pressed={p.inside.includes(f.root)} title={`Deploy ${f.root}`} onClick={() => p.setFolders(p.inside.includes(f.root) ? p.inside.filter((r) => r !== f.root) : [...p.inside, f.root])}>
                <Folder size={13} strokeWidth={1.5} />
                {f.root}
              </button>
            ))}
            {p.joins.filter((j) => !j.oneOf).map((j) => (
              <button key={j.id} type="button" aria-pressed={j.on} onClick={() => p.turn(j.id)}>
                {j.on ? <Quiet kind={j.kind} size={14} /> : <Plus size={13} />}
                {(j.on ? "Connects to " : "Connect to ") + j.name}
                {j.on && <X size={12} />}
              </button>
            ))}
            {!!p.apart?.length && <span>Admins connect {p.apart.join(" and ")}</span>}
            {p.options && (
              <button type="button" className="ad-quiet" onClick={p.options}>
                More options
              </button>
            )}
          </div>
        )}
        {on && asked && !making && (
          <div className="ad-asks">
            {p.asks.map((a) => (
              <label key={a.id}>
                <code title={a.say ?? a.name}>{a.name}</code>
                <input type="password" autoComplete="off" spellCheck={false} aria-label={a.say ? `${a.name}: ${a.say}` : a.name} placeholder={a.say ?? (a.was || "Not set")} value={p.answers[a.id] ?? a.was} onChange={(e) => p.answer(a.id, e.target.value)} />
                {anyWillDo(a.name) && !(p.answers[a.id] ?? a.was) && (
                  <button type="button" title="A random value, which nobody sees" onClick={() => p.makeUp(a.id)}>
                    Make one up
                  </button>
                )}
              </label>
            ))}
          </div>
        )}
      </div>
    );
  };
  const heading = (label: string) => <h3 key={label}>{label}</h3>;
  const failed = tiles.find((i) => i.id === p.wrong?.id);
  const grid = tiles.length > 0 && (
    <Fragment key="tiles">
      <div className="ad-tiles" style={{ "--columns": columns } as CSSProperties}>
        {tiles.map((i) => {
          const corner = p.corner(i);
          const tile = (
            <button key={i.id} type="button" data-cursor={i.id === item?.id || undefined} aria-disabled={!!busy || undefined} onFocus={() => !busy && p.pick(i.id)} onClick={() => p.go(i)}>
              {busy?.id === i.id ? <LoaderCircle size={24} strokeWidth={1.5} className="ad-spin" /> : <Mark item={i} size={24} />}
              {i.title}
              {i.act === "Ask" && <small>Ask</small>}
            </button>
          );
          return corner ? (
            <div key={i.id} className="ad-tile">
              {tile}
              <button type="button" className="ad-corner" aria-label={corner.about} title={corner.about} onClick={() => (corner.run(), input.current?.focus())}>
                {corner.says}
                <ChevronDown size={12} />
              </button>
            </div>
          ) : (
            tile
          );
        })}
      </div>
      {p.wrong && failed && (
        <div className="ad-wrong" role="alert">
          <p>
            <strong>{failed.title}</strong> {p.wrong.says}
          </p>
          <Exact key={p.wrong.exact} text={p.wrong.exact} />
        </div>
      )}
      {p.later && <p>{p.later}</p>}
    </Fragment>
  );
  const lost = p.lost && (
    <div className="ad-lost" role="status">
      <Quiet kind="repo" logo="github" size={22} />
      <div>
        <span>{p.lost.says}</span>
        <Exact key={p.lost.exact} text={p.lost.exact} />
      </div>
      <button type="button" aria-disabled={p.lost.busy || undefined} onClick={() => !p.lost!.busy && p.lost!.run()}>
        {p.lost.act}
      </button>
    </div>
  );
  const plainly = !typed && !p.given && !held && !scope;
  return (
    <div className={`ad-field ${inline ? "ad-inline" : "pop"}`} data-place={adding.place} role={inline ? undefined : "dialog"} aria-label={inline ? undefined : from ? `Connect ${from.name}` : `Add to ${p.name}`} ref={root} onKeyDown={key}
      // A press leaves the focus in the box: Enter stays its own, and nothing opens or closes under the pointer before it's let go.
      onMouseDown={(e) => (e.target as Element).closest("button") && e.preventDefault()}
    >
      <div className="ad-top">
        {held ? (
          <button type="button" className="ad-chip" onClick={p.letGo} aria-label={`Let go of ${held.name}`}>
            {held.item?.icon === "folder" ? <Folder size={13} /> : <FileText size={13} />}
            <span title={held.name}>{held.name}</span>
            <X size={12} />
          </button>
        ) : scope ? (
          <button type="button" className="ad-chip" onClick={() => (p.look(undefined), input.current?.focus())} aria-label="Back to everything">
            {scope !== "more" && <Face kind={scope === "mcp" ? "mcp_upstream" : scope === "code" ? "service" : "repo"} size={13} />}
            {scopes[scope][0] || p.foot.more}
            <X size={12} />
          </button>
        ) : (
          <Plus size={18} strokeWidth={1.75} />
        )}
        <input
          ref={input}
          value={p.text}
          aria-label="Add"
          style={p.hidden ? ({ WebkitTextSecurity: "disc" } as CSSProperties) : undefined}
          placeholder={held ? "" : scope ? scopes[scope][1] : boxSays(from, p.links)}
          spellCheck={false}
          autoComplete="off"
          onChange={(e) => p.type(e.target.value)}
          onPaste={(e) => {
            const words = e.clipboardData.getData("text");
            if (!words.trim() || (typed && !words.includes("\n") && e.currentTarget.selectionEnd! - e.currentTarget.selectionStart! < p.text.length)) return;
            e.preventDefault();
            p.paste(words);
          }}
        />
        {/* What Enter would do, for whoever doesn't see the row it stands on. */}
        <span className="sr-only" aria-live="polite">
          {typed && item ? [item.title, item.sub, item.act].filter(Boolean).join(", ") : ""}
        </span>
        {!inline && <kbd>esc</kbd>}
        {!inline && (
          <button type="button" className="ad-close" onClick={p.close} aria-label="Close">
            <X size={18} strokeWidth={1.5} />
          </button>
        )}
      </div>
      <div className="ad-list">
        {plainly && p.made.length > 0 && (
          <p className="ad-made" role="status">
            {p.made.slice(0, 5).map((m) => (
              <Quiet key={m.name} kind={m.kind} size={16} />
            ))}
            <span className={p.made.some((m) => m.still) ? "shimmer" : undefined}>
              {p.made.some((m) => m.still) ? `Making ${few(p.made.map((m) => m.name))}.` : `${few(p.made.map((m) => m.name))} ${p.made.length > 1 ? "are" : "is"} ready.`} Now your code.
            </span>
          </p>
        )}
        {p.lead && grid}
        {p.github && (
          <button type="button" className="ad-row ad-github" data-next={toGithub || undefined} disabled={p.github.off || p.github.busy} onClick={p.github.run}>
            <Quiet kind="repo" logo="github" size={22} />
            <strong>{p.github.busy ? "Going to GitHub" : p.github.name}</strong>
            <em>{p.github.busy ? <LoaderCircle size={15} className="ad-spin" /> : (p.github.problem ?? "to see your repositories")}{toGithub && <kbd><CornerDownLeft size={12} /></kbd>}</em>
          </button>
        )}
        {!!p.given?.length && (
          <ul className="ad-names">
            {p.given.slice(0, 8).map((g) => (
              <li key={g.key}>
                <code>{g.key}</code>
                <span aria-label="hidden">••••••••</span>
              </li>
            ))}
            {p.given.length > 8 && <li>and {p.given.length - 8} more</li>}
          </ul>
        )}
        {p.unread?.slice(0, 3).map((line) => (
          <p key={line} className="ad-wrong">
            {line}
          </p>
        ))}
        {!!p.given && !items.length && <p>There's nowhere to set {p.given.length === 1 ? "it" : "them"} yet.</p>}
        {p.nothing && <p>{p.nothing}</p>}
        {here.length > 0 && heading(`Already in ${p.name}`)}
        {here.map(row)}
        {/* Nothing is picked then, so Enter doesn't add it. */}
        {items.length === 1 && items[0].guess && <p>Nothing here is called {typed}.</p>}
        {items.map((i, n) => (
          <Fragment key={i.id}>
            {i.under && i.under !== items[n - 1]?.under && heading(i.under)}
            {row(i)}
          </Fragment>
        ))}
        {p.waiting && [0, 1, 2, 3].map((i) => <div key={i} className="ad-wait" aria-hidden="true" />)}
        {!typed && lost}
        {!p.lead && tiles.length > 0 && (rows.length > 0 || p.waiting || p.github || lost) && heading("New")}
        {!p.lead && grid}
        {typed && !p.given && !p.hidden && !order.length && <p>{p.missing ? p.missing : <>Nothing called {typed}. {(!scope || scope === "code") && p.takes && (p.takes === "app" ? "A Git link or an image name works too." : "A Git link works too.")}</>}</p>}
        {typed && lost}
      </div>
      {plainly && !from && (p.foot.folder || p.foot.file || p.foot.more) && (
        <footer>
          {p.foot.folder && (
            <button type="button" onClick={() => folder.current!.click()}>
              <Folder size={14} strokeWidth={1.5} /> Folder
            </button>
          )}
          {p.foot.file && (
            <button type="button" onClick={() => files.current!.click()}>
              <FileText size={14} strokeWidth={1.5} /> <span className={p.foot.folder ? "ad-wide" : undefined}>{p.foot.file}</span>
              {p.foot.folder && <span className="ad-narrow">File</span>}
            </button>
          )}
          {p.foot.more && (
            <button type="button" className="ad-end" onClick={() => (p.look("more"), input.current?.focus())}>
              {p.foot.more} <ChevronRight size={14} strokeWidth={1.5} />
            </button>
          )}
        </footer>
      )}
      <input type="file" ref={files} hidden aria-label={`A ${p.foot.file ?? ".env file"}`} onChange={(e) => (take(e.target.files), (e.target.value = ""))} />
      <input
        type="file"
        hidden
        aria-label="A folder to deploy"
        ref={(el) => {
          folder.current = el;
          el?.setAttribute("webkitdirectory", "");
        }}
        onChange={(e) => (take(e.target.files), (e.target.value = ""))}
      />
    </div>
  );
}
