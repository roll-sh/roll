import { Shuffle } from "lucide-react";
import type { Avatar } from "@/lib/bots-api";
import { BOT_COLORS, colorVars, type BotColor } from "@/lib/bot-color";
import { BotAvatar } from "./bot-avatar";

const NAME: Record<BotColor, string> = { blue: "Blue", sky: "Sky", teal: "Teal", green: "Green", lime: "Lime", yellow: "Yellow", red: "Red", pink: "Pink", violet: "Violet", slate: "Slate" };
export const colorName = (c: BotColor) => NAME[c];

/**
 * A bot's look, chosen from rows (docs/code/bots.md §10.2): faces drawn from seeds in the chosen
 * colour (a null seed is the face its handle draws), with a shuffle for more, and the ten colours
 * as round swatches. The new-bot dialog and the settings' Look use the same two.
 */
export function FaceRow({ owner, handle = "new-bot", seeds, value, color, onPick, onShuffle, size = 36 }: { owner: string; handle?: string; seeds: (string | null)[]; value: string | null; color: BotColor; onPick: (seed: string | null) => void; onShuffle: () => void; size?: number }) {
  return (
    <div role="radiogroup" aria-label="Face" className="flex flex-wrap items-center gap-1">
      {seeds.map((seed) => {
        const on = seed === value;
        const avatar: Avatar = { kind: "generated", seed, color };
        return (
          <button
            key={seed ?? "own"}
            type="button"
            role="radio"
            value={seed ?? ""}
            aria-checked={on}
            aria-label={`Face ${seeds.indexOf(seed) + 1}`}
            onClick={() => onPick(seed)}
            className={`min-h-6 min-w-6 grid place-items-center rounded-xl p-1 outline-none transition-[background-color,box-shadow] duration-150 focus-visible:ring-2 focus-visible:ring-accent/60 ${on ? "bg-fg/[0.07] shadow-[inset_0_0_0_1px_var(--line-3)]" : "hover:bg-fg/[0.05]"}`}
          >
            <BotAvatar owner={owner} handle={handle} avatar={avatar} size={size} />
          </button>
        );
      })}
      <button type="button" onClick={onShuffle} aria-label="More faces" title="More faces" className="grid size-10 place-items-center rounded-xl text-muted outline-none transition-colors duration-150 hover:bg-fg/[0.05] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60">
        <Shuffle className="size-4" />
      </button>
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
