import { useContext, useEffect, useState, type ReactNode } from "react";
import { ArrowLeft, Check, Copy } from "lucide-react";
import { ShellMenu } from "@/components/shell-context";
import { copyPlain } from "@/lib/clipboard";
import { toneOf, type Look } from "@/lib/look";
import { useUnreachableSince } from "@/lib/reach";
import { KIND_LABEL } from "@/lib/workspace-resources";
import type { SideRow } from "../workspace/side-places";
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
export function Where({ text }: { text: string }) {
  const [copied, copy] = useCopied();
  return (
    <button className="rp-where" title={text} aria-label={copied ? "Copied" : "Copy " + text} data-copied={copied || undefined} onClick={() => copy(text)}>
      <span>{text}</span>
      {copied ? <Check /> : <Copy />}
    </button>
  );
}

/** A dot and what it says. Where there's no room for the words the dot stays, and says them when it's pointed at. */
export function Said({ tone, why, children }: { tone: Tone; why?: string; children: string }) {
  return (
    <span className="rp-said" data-tone={tone} title={why ? `${children}: ${why}` : children}>
      <i />
      <span>{children}</span>
    </span>
  );
}

/** What a page says of itself in its top row. */
export type Says = {
  /** What it's called and what stands beside that ("" for nothing), when the page knows better than its card. */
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

type Row = {
  /** The way back, which is the sidebar's where there is one. */
  back: { name: string; to: string; esc?: boolean; go: () => void };
  /** Next to the way back. */
  beside?: ReactNode;
  face: ReactNode;
  called?: string;
  kind?: string;
  /** Under its name. */
  under?: ReactNode;
  /** How it does. `long` has a line of its own on a phone. */
  state?: ReactNode;
  long?: boolean;
  onState?: () => void;
  label: string;
  places: readonly Pick<SideRow, "id" | "name" | "href" | "here" | "go">[];
  children?: ReactNode;
};
/**
 * What's open and how it does, over everything it shows. The way back and the places are the sidebar's
 * (side.tsx); they show here where that's away, as on a phone.
 */
export function HeadRow({ back, beside, face, called, kind, under, state, long, onState, label, places, children }: Row) {
  const menu = useContext(ShellMenu);
  const State = onState ? "button" : "span";
  return (
    <div className="rp-head" data-side data-titlebar>
      <i className="rp-rule" />
      <span className="rp-menu">{menu}</span>
      <button className="rp-back" onClick={back.go} title={back.esc ? `${back.to} (Esc)` : back.to} aria-label={back.to}>
        <ArrowLeft />
        <span>{back.name || <Blank />}</span>
      </button>
      {beside}
      <span className="rp-slash">/</span>
      <div className="rp-title" title={kind} data-long={(called?.length ?? 0) > 14 || undefined}>
        {face}
        <div>
          <strong>
            {called ?? <Blank />} {kind && <i>{kind}</i>}
          </strong>
          {under}
        </div>
      </div>
      {state && (
        <State className="rp-state" data-long={long || undefined} onClick={onState}>
          {state}
        </State>
      )}
      <nav aria-label={label}>
        {places.map((p) => (
          // A link, so a place opens in a tab of its own too.
          <a
            key={p.id}
            className="rp-place"
            href={p.href}
            aria-current={p.here ? "page" : undefined}
            onClick={(e) => {
              if (e.metaKey || e.ctrlKey || e.shiftKey) return;
              e.preventDefault();
              p.go?.();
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

/** The top row of every card's page. It's in the canvas's first load, so what opens a menu comes as `children`. */
export function TopRow({ name, sub, logo, where, state, tone, note, onState, places, children }: Says & { places: readonly Place[]; children?: ReactNode }) {
  const { card, project, actions, close } = useOpenCard();
  const add = actions.find((a) => a.id === ADD);
  const called = name || card.name || undefined;
  /** Not said twice: a card nobody can read has only its kind for a name. */
  const kind = labelOf(card.kind);
  const { link } = usePageAddress();
  const { place, to, visit } = useWhere(places);
  const away = useUnreachableSince() !== null;
  const said = away ? "Can't reach roll" : (state ?? card.stateLabel);
  const how = away ? "bad" : (tone ?? toneOf(card));
  const noted = away ? undefined : note;
  return (
    <HeadRow
      back={{ name: project.name, to: `Back to ${useContext(Here)?.address.only ? "Home" : project.name || "the canvas"}`, esc: true, go: close }}
      beside={
        add && (
          <button type="button" className="rp-ask rp-adds" onClick={add.run}>
            {add.name}
          </button>
        )
      }
      face={<Face kind={card.kind} logo={logo ?? card.logo} />}
      called={called}
      kind={kind !== called ? kind : undefined}
      under={where ? <Where text={where} /> : (sub ?? card.sub) && <p>{sub ?? card.sub}</p>}
      // More than fits beside the button on a phone, where it gets a line of its own.
      long={`${said ?? ""}${noted ?? ""}`.length > 11}
      onState={onState}
      state={
        said && (
          <>
            <Said tone={how} why={away || state ? undefined : card.look?.why}>{said}</Said>
            {noted && <Said tone="bad">{noted}</Said>}
          </>
        )
      }
      label={called ?? kind}
      places={places.filter((p) => !p.more).map((p) => ({ id: p.id, name: p.name, href: p.href?.(card.ref) ?? link(to(p)), here: p === place, go: () => visit(p) }))}
    >
      {children}
    </HeadRow>
  );
}
