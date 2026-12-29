import { ImageUp, RotateCcw, Search } from "lucide-react";
import { useRef, useState } from "react";
import { IDENTITY_COLORS } from "@/lib/agents-api";
import { COLOR_LABEL } from "@/lib/agents-identity";
import { changeDesk, hasLook, type Desk, type DeskChange } from "@/lib/desks";
import { shrink } from "@/lib/shrink-picture";
import { Popover, PopoverPopup } from "../agents/ui/popover";
import { useOpening } from "../agents/ui/opening";
import { DeskIcon } from "./desk-icon";
import { ICONS } from "./desk-icons";

/** Each with the words it's found by. */
const EMOJI =
  "🌸 flower blossom,🌵 cactus plant,🍄 mushroom,🌱 plant sprout,🌈 rainbow,🌙 moon night,☀️ sun,🔥 fire hot,⚡️ fast lightning,🌊 wave sea water,🌍 world earth,🪐 planet space,🦊 fox animal,🐸 frog animal,🐙 octopus animal,🐝 bee animal,🐱 cat pet animal,🐶 dog pet animal,🐼 panda animal,🐧 penguin animal,🦄 unicorn animal,🐢 turtle animal,🦉 owl bird animal,🐳 whale sea animal,🍩 donut food,🍕 pizza food,🍪 cookie food,🍓 strawberry fruit food,🥑 avocado fruit food,🍜 noodles food,☕️ coffee,🧋 tea drink,👾 game alien,🎮 game play,🎧 music headphones,🎨 art design,📚 books read docs,📷 camera photo,🎬 movie video,🎲 dice game luck,🚀 rocket launch,🛰️ satellite space,🧪 test lab science,🛠️ tools build fix,💼 work job briefcase,🏠 home house,🏢 office company,🛒 shop cart buy,📦 package box ship,📊 chart data numbers,💸 money billing,🔐 lock security,🧠 brain ai,🤖 robot bot ai,👻 ghost,🧸 bear toy,🎁 gift present,🎉 party,💎 gem diamond,❤️ heart love"
    .split(",")
    .map((e) => e.split(/ (.*)/) as [emoji: string, words: string]);

/** Of a picture of theirs: twice the largest it's shown at. */
const PX = 96;
const MAX = 40_000;

const cell = "grid size-8 place-items-center rounded-lg outline-none transition-[background-color,color,scale] duration-150 active:scale-90 focus-visible:ring-2 focus-visible:ring-accent/60";
const lit = (on: boolean) => (on ? "bg-fg/[0.1] text-fg inset-shadow-highlight" : "text-muted hover:bg-fg/[0.05] hover:text-fg");
const act = "inline-flex h-7 items-center gap-1.5 rounded-md px-2 text-[12px] text-muted outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60";

/**
 * A desk's picture: an icon in a colour, an emoji or a picture of theirs. Each press shows at once wherever
 * the desk is. The one field finds an icon or an emoji by a word, and takes any emoji typed into it.
 */
export function Looks({ desk }: { desk: Desk }) {
  const [find, setFind] = useState("");
  const [error, setError] = useState("");
  const file = useRef<HTMLInputElement>(null);
  /** One picture at a time. */
  const wear = (look: DeskChange) => {
    setError("");
    changeDesk(desk.id, { icon: null, emoji: undefined, image: undefined, ...look });
  };
  const word = find.trim().toLowerCase();
  const has = (words: string) => !word || words.split(" ").some((w) => w.startsWith(word));
  const icons = Object.entries(ICONS).filter(([name, [, words]]) => has(`${name} ${words}`));
  const emoji = EMOJI.filter(([, words]) => has(words));
  const own = desk.emoji && !word && !EMOJI.some(([e]) => e === desk.emoji) ? desk.emoji : null;
  const picture = async (f: File | undefined) => {
    if (!f) return;
    try {
      wear({ image: await shrink(f, PX, MAX) });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  const emojiCell = (e: string, label: string) => (
    <button key={e} type="button" aria-label={label} title={label} aria-pressed={desk.emoji === e} onClick={() => wear(desk.emoji === e ? {} : { emoji: e })} className={`${cell} text-[17px] ${lit(desk.emoji === e)}`}>
      {e}
    </button>
  );
  return (
    <section aria-label="Icon" className="flex max-h-full w-[288px] max-w-full flex-col">
      <label className="flex items-center gap-2 border-b border-line px-3">
        <Search aria-hidden className="size-3.5 shrink-0 text-subtle" />
        <input
          aria-label="Find an icon, or type any emoji"
          placeholder="Find an icon, or type any emoji"
          value={find}
          onChange={(e) => {
            const typed = lastEmoji(e.target.value);
            if (typed) wear({ emoji: typed });
            setFind(typed ? "" : e.target.value);
          }}
          autoComplete="off"
          className="h-10 min-w-0 flex-1 bg-transparent text-[12.5px] outline-none placeholder:text-subtle"
        />
      </label>
      <div className="h-[232px] min-h-0 shrink overflow-y-auto overscroll-contain px-2 py-2 [scrollbar-width:thin]">
        <div className="grid grid-cols-[repeat(auto-fill,32px)] justify-between gap-y-0.5">
          {own && emojiCell(own, "Your emoji")}
          {icons.map(([name, [Icon]]) => {
            const on = desk.icon === name;
            return (
              <button key={name} type="button" aria-label={name} title={name} aria-pressed={on} onClick={() => wear(on ? {} : { icon: name })} className={`${cell} ${lit(on)}`} style={on && desk.color ? { color: `var(--id-${desk.color})` } : undefined}>
                <Icon className="size-4" strokeWidth={1.5} />
              </button>
            );
          })}
          {emoji.map(([e, words]) => emojiCell(e, words.split(" ")[0]))}
        </div>
        {!icons.length && !emoji.length && <p className="px-1 py-3 text-[12.5px] text-subtle">Nothing called that. Type any emoji here instead.</p>}
      </div>
      <div role="group" aria-label="Colour" className="flex items-center justify-between border-t border-line px-2.5 py-2">
        {[undefined, ...IDENTITY_COLORS].map((c) => (
          <button
            key={c ?? "none"}
            type="button"
            aria-label={c ? COLOR_LABEL[c] : "No colour"}
            title={c ? COLOR_LABEL[c] : "No colour"}
            aria-pressed={desk.color === c}
            onClick={() => changeDesk(desk.id, { color: c })}
            className={`grid size-6 place-items-center rounded-full outline-none transition-[box-shadow,scale] duration-150 active:scale-90 focus-visible:ring-2 focus-visible:ring-accent/60 ${desk.color === c ? "shadow-[0_0_0_1.5px_var(--fg)]" : "hover:shadow-[0_0_0_1.5px_var(--line-3)]"}`}
          >
            <span className={`size-4 rounded-full ${c ? "" : "border border-dashed border-subtle"}`} style={c && { background: `var(--id-${c})` }} />
          </button>
        ))}
      </div>
      <div className="flex items-center gap-1 border-t border-line p-1.5">
        <button type="button" onClick={() => file.current?.click()} className={act}>
          {desk.image ? <DeskIcon desk={desk} size={14} /> : <ImageUp className="size-3.5" />}
          {desk.image ? "Another picture" : "Your own picture"}
        </button>
        {hasLook(desk) && (
          <button type="button" onClick={() => wear({})} className={`${act} ml-auto`}>
            <RotateCcw className="size-3.5" />
            Default
          </button>
        )}
        <input
          ref={file}
          type="file"
          aria-label="Your own picture"
          accept="image/png,image/jpeg,image/webp"
          className="hidden"
          onChange={(e) => {
            void picture(e.target.files?.[0]);
            e.target.value = "";
          }}
        />
      </div>
      {error && (
        <p role="alert" className="px-3.5 pb-2.5 text-[12px] text-danger">
          {error}
        </p>
      )}
    </section>
  );
}

/** The same over a mark in the sidebar, from its menu. */
export function LooksPopup({ desk, at, side, onClose }: { desk: Desk; at: () => Element | null; side: "top" | "bottom"; onClose: () => void }) {
  return (
    <Popover {...useOpening(onClose)}>
      <PopoverPopup anchor={at} side={side} align="start" sideOffset={6}>
        <Looks desk={desk} />
      </PopoverPopup>
    </Popover>
  );
}

/** The last one typed, whole (a flag or a family is several characters); letters aren't any. */
function lastEmoji(text: string): string | undefined {
  const all = typeof Intl.Segmenter === "function" ? [...new Intl.Segmenter().segment(text)].map((x) => x.segment) : Array.from(text);
  return all.filter((x) => /\p{Extended_Pictographic}|\p{Regional_Indicator}/u.test(x)).at(-1);
}
