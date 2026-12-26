import { useContext, useEffect, useState, type ReactNode } from "react";
import { ArrowLeft, Check, Copy } from "lucide-react";
import { ShellMenu } from "@/components/shell-context";
import { copyPlain } from "@/lib/clipboard";
import { toneOf, type Look } from "@/lib/look";
import { useUnreachableSince } from "@/lib/reach";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { Here, usePageAddress, type Change } from "./address";
import { Face } from "./face";
import { useOpenCard } from "./open";
import type { CardKind, PageCard, Place } from "./page";

type Tone = Look["tone"];

export const labelOf = (kind: CardKind) => (kind === "secrets" ? "" : KIND_LABEL[kind]);
/** Copied, for as long as it takes to read that. */
export function useCopied() {
  const [copied, set] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const id = setTimeout(() => set(false), 1600);
    return () => clearTimeout(id);
  }, [copied]);
  return [copied, (text: string) => void copyPlain(text).then(() => set(true), () => {})] as const;
}

/** The action that puts what's in no project into one. Its button stands where the project's name does. */
export const ADD = "add-to-project";

/** A name that isn't known yet has its place. */
const Blank = () => <span className="rp-blank" aria-hidden />;

/** Where it answers. A click takes it along. */
function Where({ text }: { text: string }) {
  const [copied, copy] = useCopied();
  return (
    <button className="rp-where" title={text} aria-label={copied ? "Copied" : "Copy " + text} data-copied={copied || undefined} onClick={() => copy(text)}>
      <span>{text}</span>
      {copied ? <Check /> : <Copy />}
    </button>
  );
}

/** A dot and what it says. Where there's no room for the words the dot stays, and says them when it's pointed at. */
function Said({ tone, why, children }: { tone: Tone; why?: string; children: string }) {
  return (
    <span className="rp-said" data-tone={tone} title={why ? `${children}: ${why}` : children}>
      <i />
      <span>{children}</span>
    </span>
  );
}

/** What a page says of itself in its top row. */
export type Says = {
  /** What it's called and the line under that, when the page knows better than its card. */
  name?: string;
  sub?: string;
  /** Its mark, when the page knows better than its card, as an app's framework from its deploys. The card's stays until then. */
  logo?: PageCard["logo"];
  /** Where it answers, to copy: a host, never a password. */
  where?: string;
  /** How it is, when the page knows better than its card. */
  state?: string;
  tone?: Tone;
  /** Something that needs a person, in a word or two. */
  note?: string;
  /** Where a click on the two above goes. */
  onState?: () => void;
};

/** Where the page is among its places, and how it goes to another. */
export function useWhere(places: readonly Place[]) {
  const { card } = useOpenCard();
  const { asked, go, leave } = usePageAddress();
  const place = places.find((p) => !p.href && p.id === asked.place) ?? places[0];
  const to = (p: Place): Change => ({ place: p === places[0] ? null : p.id });
  return { place, to, visit: (p: Place) => (p.href ? leave(p.href(card.ref)) : go(to(p))) };
}

/** The top row of every page. It's in the canvas's first load, so what opens a menu comes as `children`. */
export function TopRow({ name, sub, logo, where, state, tone, note, onState, places, children }: Says & { places: readonly Place[]; children?: ReactNode }) {
  const { card, project, actions, close } = useOpenCard();
  const add = actions.find((a) => a.id === ADD);
  const back = `Back to ${useContext(Here)?.address.only ? "Home" : project.name || "the canvas"}`;
  const called = name || card.name || undefined;
  /** Not said twice: a card nobody can read has only its kind for a name. */
  const kind = labelOf(card.kind);
  const { link } = usePageAddress();
  const { place, to, visit } = useWhere(places);
  const menu = useContext(ShellMenu);
  const away = useUnreachableSince() !== null;
  const State = onState ? "button" : "span";
  const said = away ? "Can't reach roll" : (state ?? card.stateLabel);
  const how = away ? "bad" : (tone ?? toneOf(card));
  const noted = away ? undefined : note;
  /** More than fits beside the button on a phone, where it gets a line of its own. */
  const long = `${said ?? ""}${noted ?? ""}`.length > 11;
  return (
    <div className="rp-head" data-titlebar>
      <i className="rp-rule" />
      <span className="rp-menu">{menu}</span>
      <button className="rp-back" onClick={close} title={`${back} (Esc)`} aria-label={back}>
        <ArrowLeft />
        <span>{project.name || <Blank />}</span>
      </button>
      {add && (
        <button type="button" className="rp-ask rp-adds" onClick={add.run}>
          {add.name}
        </button>
      )}
      <span className="rp-slash">/</span>
      <div className="rp-title" data-long={(called?.length ?? 0) > 14 || undefined}>
        <Face kind={card.kind} logo={logo ?? card.logo} />
        <div>
          <strong>
            {called ?? <Blank />} {kind !== called && <i>{kind}</i>}
          </strong>
          {where ? <Where text={where} /> : <p>{sub ?? card.sub}</p>}
        </div>
      </div>
      {said && (
        <State className="rp-state" data-long={long || undefined} onClick={onState}>
          <Said tone={how} why={away || state ? undefined : card.look?.why}>{said}</Said>
          {noted && <Said tone="bad">{noted}</Said>}
        </State>
      )}
      <nav aria-label={called ?? kind}>
        {places
          .filter((p) => !p.more)
          .map((p) => (
            // A link, so a place opens in a tab of its own too.
            <a
              key={p.id}
              className="rp-place"
              href={p.href?.(card.ref) ?? link(to(p))}
              aria-current={p === place ? "page" : undefined}
              onClick={(e) => {
                if (e.metaKey || e.ctrlKey || e.shiftKey) return;
                e.preventDefault();
                visit(p);
              }}
            >
              {p.name}
            </a>
          ))}
      </nav>
      {children}
    </div>
  );
}
