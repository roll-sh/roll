import { Shuffle } from "lucide-react";
import { useState } from "react";
import type { Avatar, BotRow } from "@/lib/bots-api";
import { BOT_COLORS, colorVars, faceSeeds, seedOf, type BotColor } from "@/lib/bot-color";
import { BUILDS, faceTraits, type BuildKind } from "@/lib/bot-face";
import { radioArrows } from "../menu-keys";
import { BotAvatar } from "./bot-avatar";

const NAME: Record<BotColor, string> = { blue: "Blue", sky: "Sky", teal: "Teal", green: "Green", lime: "Lime", yellow: "Yellow", red: "Red", pink: "Pink", violet: "Violet", slate: "Slate" };
export const colorName = (c: BotColor) => NAME[c];

const LABEL: Partial<Record<BuildKind, string>> = { bare: "Classic", soft: "Rounded", split: "Two-tone" };
const buildName = (build: BuildKind) => LABEL[build] ?? build[0].toUpperCase() + build.slice(1);

interface FaceChoices {
  seeds: (string | null)[];
  limit: number;
  recent: string[];
}

/** Keep a short history of the compact rows so Shuffle visits the whole collection. */
export function faceChoices(owner: string, bots: readonly BotRow[], current?: BotRow, previous?: FaceChoices): FaceChoices {
  const taken = bots.filter((b) => b.owner.toLowerCase() === owner.toLowerCase()).map((b) => seedOf(b.owner, b.handle, b.avatar));
  const selected = current && seedOf(owner, current.handle, current.avatar);
  const own = current?.avatar.kind === "generated" ? current.avatar.seed ?? null : null;
  const limit = current ? 10 : 7;
  const recent = previous?.recent ?? [];
  const alternatives = faceSeeds(taken, selected, recent);
  const seeds = current ? [own, ...alternatives] : alternatives;
  // The pinned face also counts as seen if a person picks a different one next.
  const row = seeds.slice(0, limit).map((seed) => seedOf(owner, current?.handle ?? "new-bot", { kind: "generated", seed }));
  const history = [...recent, ...row];
  const complete = new Set(history.map((s) => faceTraits(s).build)).size === BUILDS.length;
  return { seeds, limit, recent: complete ? row : history };
}

/** The same live previews in the short row and the full collection, in the chosen colour. */
export function FaceRow({ owner, handle = "new-bot", choices, value, color, onPick, onShuffle, size = 36 }: { owner: string; handle?: string; choices: FaceChoices; value: string | null; color: BotColor; onPick: (seed: string | null) => void; onShuffle: () => void; size?: number }) {
  const [expanded, setExpanded] = useState(false);
  const { seeds, limit } = choices;
  const buildOf = (seed: string | null) => faceTraits(seedOf(owner, handle, { kind: "generated", seed })).build;
  const selected = buildOf(value);
  // Undo or an edit from another device can restore a different seed for the same shape.
  const options = seeds.map((seed) => {
    const build = buildOf(seed);
    return { build, seed: build === selected ? value : seed };
  });
  const visible = expanded ? options.sort((a, b) => BUILDS.indexOf(a.build) - BUILDS.indexOf(b.build)) : options.slice(0, limit);
  // A pick from further down the collection stays in view after it's collapsed.
  if (!visible.some((f) => f.seed === value)) visible[limit - 1] = { build: selected, seed: value };
  return (
    <div>
      <div className="mb-1.5 flex items-center gap-2 text-[11.5px] font-medium text-subtle">
        <span>Face</span>
        <span className="font-normal text-muted">· {buildName(selected)}</span>
        <button type="button" aria-expanded={expanded} onClick={() => setExpanded(!expanded)} className="ml-auto rounded px-1 text-muted hover:text-fg focus-visible:outline-accent">
          {expanded ? "Show fewer" : `All ${BUILDS.length}`}
        </button>
        <button type="button" onClick={onShuffle} aria-label="More faces" title="More faces" className="-my-1 grid size-6 place-items-center rounded-md text-muted outline-none transition-colors duration-150 hover:bg-fg/[0.05] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60">
          <Shuffle className="size-3.5" strokeWidth={1.5} />
        </button>
      </div>
      <div role="radiogroup" aria-label="Face" className="flex flex-wrap items-center gap-1" onKeyDown={(e) => radioArrows(e, visible.map((f) => f.seed), value, onPick)}>
        {visible.map(({ seed, build }) => {
          const on = seed === value;
          const avatar: Avatar = { kind: "generated", seed, color };
          const name = buildName(build);
          return (
            <button
              key={seed ?? "own"}
              type="button"
              role="radio"
              tabIndex={on ? 0 : -1}
              value={seed ?? ""}
              aria-checked={on}
              aria-label={name}
              title={name}
              onClick={() => onPick(seed)}
              className={`min-h-6 min-w-6 grid place-items-center rounded-xl p-1 outline-none transition-[background-color,box-shadow] duration-150 focus-visible:ring-2 focus-visible:ring-accent/60 ${on ? "bg-fg/[0.07] shadow-[inset_0_0_0_1px_var(--line-3)]" : "hover:bg-fg/[0.05]"}`}
            >
              <BotAvatar owner={owner} handle={handle} avatar={avatar} size={size} />
            </button>
          );
        })}
      </div>
    </div>
  );
}

export function ColorRow({ value, onPick, size = 24 }: { value: BotColor; onPick: (c: BotColor) => void; size?: number }) {
  return (
    <div role="radiogroup" aria-label="Colour" className="flex flex-wrap items-center gap-2">
      {BOT_COLORS.map((c) => {
        const on = c === value;
        return (
          <button
            key={c}
            type="button"
            role="radio"
            aria-checked={on}
            aria-label={NAME[c]}
            title={NAME[c]}
            onClick={() => onPick(c)}
            className={`relative rounded-full outline-none transition-transform duration-150 focus-visible:ring-2 focus-visible:ring-accent/60 focus-visible:ring-offset-2 focus-visible:ring-offset-(--bg) ${on ? "" : "hover:scale-110 motion-reduce:hover:scale-100"}`}
            style={{ background: colorVars(c).fill, width: size, height: size }}
          >
            <span aria-hidden className={`absolute -inset-[3px] rounded-full border-[1.5px] border-fg/80 transition-opacity duration-150 ${on ? "opacity-100" : "opacity-0"}`} />
          </button>
        );
      })}
    </div>
  );
}
