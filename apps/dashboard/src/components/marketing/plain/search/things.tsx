import type { ReactNode } from "react";

export type ThingId = "desk-lamp" | "floor-lamp" | "mug" | "coffee-pot" | "teapot" | "umbrella" | "raincoat" | "chair" | "stool" | "sofa" | "clock" | "radio" | "backpack" | "plant";

export interface Thing {
  id: ThingId;
  name: string;
  /** What's written about it in the shop, which is searched too. */
  about: string;
  price: number;
  sold: number;
  /** Drawn in a square of 120, standing on its bottom edge. */
  drawn: ReactNode;
}

const METAL = "#8b919b";
const DARK = "#5d636d";

/** A little shop. Every thing is drawn here, in flat colours that hold on black and on white. */
export const THINGS: readonly Thing[] = [
  {
    id: "desk-lamp", name: "Yellow desk lamp", about: "Bends to where you read", price: 49, sold: 310,
    drawn: (
      <>
        <path d="M54 114 34 72l34-38" fill="none" stroke={METAL} strokeWidth="6" strokeLinejoin="round" />
        <rect x="32" y="112" width="46" height="8" rx="4" fill="#f4c630" />
        <circle cx="34" cy="72" r="6" fill={DARK} />
        <circle cx="89" cy="58" r="11" fill="#fff3c4" />
        <path d="m59 30 17-15 37 33-41 27z" fill="#f4c630" />
        <path d="m59 30 17-15 6 5-20 21z" fill="#c79d18" />
      </>
    ),
  },
  {
    id: "floor-lamp", name: "Tall lamp", about: "Lights up a living room corner", price: 89, sold: 120,
    drawn: (
      <>
        <path d="M60 38v78" stroke={METAL} strokeWidth="5" />
        <path d="M38 120a22 9 0 0 1 44 0z" fill={DARK} />
        <path d="M46 2h28l14 40H32z" fill="#5aa98a" />
        <path d="M32 42h56l-2-6H34z" fill="#3d8469" />
      </>
    ),
  },
  {
    id: "mug", name: "Coffee mug", about: "A big one, for the kitchen", price: 12, sold: 2140,
    drawn: (
      <>
        <path d="M80 68h10a15 15 0 0 1 0 32H80" fill="none" stroke="#e2494f" strokeWidth="9" />
        <path d="M22 54h62v52a14 14 0 0 1-14 14H36a14 14 0 0 1-14-14z" fill="#e2494f" />
        <path d="M22 54h62v9H22z" fill="#b22f36" />
      </>
    ),
  },
  {
    id: "coffee-pot", name: "Coffee pot", about: "For the stove, makes three cups in the kitchen", price: 34, sold: 640,
    drawn: (
      <>
        <path d="M80 34h20v34" fill="none" stroke={DARK} strokeWidth="9" strokeLinejoin="round" />
        <path d="M36 32 22 36l16 18z" fill="#a9afb9" />
        <path d="M36 32h48l-8 42H44z" fill="#c1c6ce" />
        <path d="M60 32h24l-8 42H60z" fill="#a9afb9" />
        <path d="M36 32a24 14 0 0 1 48 0z" fill={METAL} />
        <circle cx="60" cy="14" r="6" fill={DARK} />
        <path d="M42 80h36l10 40H32z" fill="#c1c6ce" />
        <path d="M60 80h18l10 40H60z" fill="#a9afb9" />
        <rect x="39" y="73" width="42" height="9" rx="2" fill={DARK} />
      </>
    ),
  },
  {
    id: "teapot", name: "Teapot", about: "Four cups, never drips on the kitchen table", price: 38, sold: 415,
    drawn: (
      <>
        <path d="M30 72C2 66 4 112 32 102" fill="none" stroke="#2f9c98" strokeWidth="8" />
        <path d="M86 100c18-4 12-32 26-38" fill="none" stroke="#2f9c98" strokeWidth="12" />
        <ellipse cx="60" cy="86" rx="36" ry="30" fill="#3db3ae" />
        <path d="M44 112h32l3 8H41z" fill="#237d79" />
        <path d="M37 62a23 13 0 0 1 46 0z" fill="#237d79" />
        <circle cx="60" cy="45" r="6" fill="#3db3ae" />
      </>
    ),
  },
  {
    id: "umbrella", name: "Umbrella", about: "Room for two in the rain", price: 24, sold: 980,
    drawn: (
      <>
        <path d="M60 4v104a9 9 0 0 1-19 0" fill="none" stroke={METAL} strokeWidth="5" strokeLinecap="round" />
        <path d="M6 60a54 50 0 0 1 108 0c-6-8-21-8-27 0-6-8-21-8-27 0-6-8-21-8-27 0-6-8-21-8-27 0z" fill="#ea6ba6" />
        <path d="M33 60c1-26 12-44 27-50 15 6 26 24 27 50-6-8-21-8-27 0-6-8-21-8-27 0z" fill="#c74a85" />
      </>
    ),
  },
  {
    id: "raincoat", name: "Yellow raincoat", about: "Keeps you dry, with a hood", price: 59, sold: 275,
    drawn: (
      <>
        <path d="M40 34 12 86l17 9 19-32zM80 34l28 52-17 9-19-32z" fill="#cfa41c" />
        <path d="M40 32h40l14 88H26z" fill="#f4c630" />
        <path d="M37 38C32-6 88-6 83 38z" fill="#f4c630" />
        <path d="M46 36c-3-26 31-26 28 0z" fill="#8a6c0e" />
        <path d="M60 38v82" stroke="#cfa41c" strokeWidth="3" />
        <g fill="#8a6c0e"><circle cx="67" cy="54" r="3" /><circle cx="67" cy="74" r="3" /><circle cx="67" cy="94" r="3" /></g>
      </>
    ),
  },
  {
    id: "chair", name: "Armchair", about: "Wide enough to sit sideways in, for a living room", price: 220, sold: 88,
    drawn: (
      <>
        <path d="M24 104v16M96 104v16" stroke={DARK} strokeWidth="6" />
        <rect x="24" y="24" width="72" height="76" rx="18" fill="#4f9d63" />
        <rect x="28" y="74" width="64" height="24" rx="8" fill="#79bf8a" />
        <path d="M28 92h64v18H28z" fill="#38774a" />
        <rect x="8" y="58" width="24" height="54" rx="11" fill="#438a56" />
        <rect x="88" y="58" width="24" height="54" rx="11" fill="#438a56" />
      </>
    ),
  },
  {
    id: "stool", name: "Stool", about: "To sit on at a kitchen counter", price: 45, sold: 530,
    drawn: (
      <>
        <path d="m40 40-14 80M80 40l14 80M33 88h54" fill="none" stroke={METAL} strokeWidth="6" />
        <rect x="26" y="30" width="68" height="15" rx="7.5" fill="#c3a27b" />
        <path d="M30 41h60a8 8 0 0 1-4 4H34a8 8 0 0 1-4-4z" fill="#94754f" />
      </>
    ),
  },
  {
    id: "sofa", name: "Sofa", about: "Three can sit on it, or one can nap in the living room", price: 640, sold: 61,
    drawn: (
      <>
        <path d="M16 110v10M104 110v10" stroke={DARK} strokeWidth="6" />
        <rect x="10" y="46" width="100" height="56" rx="13" fill="#4d74dd" />
        <path d="M60 48v32" stroke="#3a5bb5" strokeWidth="3" />
        <rect x="18" y="80" width="41" height="20" rx="6" fill="#86a3ee" />
        <rect x="61" y="80" width="41" height="20" rx="6" fill="#86a3ee" />
        <path d="M14 96h92v16H14z" fill="#3a5bb5" />
        <rect x="0" y="70" width="21" height="43" rx="10" fill="#5b82ea" />
        <rect x="99" y="70" width="21" height="43" rx="10" fill="#5b82ea" />
      </>
    ),
  },
  {
    id: "clock", name: "Alarm clock", about: "Two bells, impossible to miss", price: 19, sold: 760,
    drawn: (
      <>
        <path d="m36 104-10 16M84 104l10 16M60 32V18" stroke={DARK} strokeWidth="7" strokeLinecap="round" />
        <path d="M14 44a18 18 0 0 1 32-15zM106 44a18 18 0 0 0-32-15z" fill="#3b8cc0" />
        <circle cx="60" cy="74" r="40" fill="#5fb0e2" />
        <circle cx="60" cy="74" r="30" fill="#f3f5f7" />
        <path d="M60 54v20l14 9" fill="none" stroke="#262a31" strokeWidth="5" strokeLinecap="round" strokeLinejoin="round" />
      </>
    ),
  },
  {
    id: "radio", name: "Radio", about: "Plays in the kitchen or the living room", price: 72, sold: 205,
    drawn: (
      <>
        <path d="M92 54 108 8" stroke={METAL} strokeWidth="4" strokeLinecap="round" />
        <rect x="6" y="50" width="108" height="70" rx="12" fill="#d8cdb4" />
        <circle cx="38" cy="85" r="23" fill="#4a463e" />
        <circle cx="38" cy="85" r="10" fill="#8b8472" />
        <rect x="70" y="64" width="34" height="14" rx="3" fill="#4a463e" />
        <path d="M88 64v14" stroke="#e2494f" strokeWidth="3" />
        <circle cx="78" cy="98" r="7" fill="#8b8472" /><circle cx="97" cy="98" r="7" fill="#8b8472" />
      </>
    ),
  },
  {
    id: "backpack", name: "Backpack", about: "Fits a laptop and a lunch", price: 79, sold: 345,
    drawn: (
      <>
        <path d="M46 24v-6a14 14 0 0 1 28 0v6" fill="none" stroke="#6a4fd0" strokeWidth="7" />
        <rect x="12" y="66" width="18" height="44" rx="8" fill="#6a4fd0" /><rect x="90" y="66" width="18" height="44" rx="8" fill="#6a4fd0" />
        <path d="M22 54a38 38 0 0 1 76 0v52a14 14 0 0 1-14 14H36a14 14 0 0 1-14-14z" fill="#8d74ec" />
        <rect x="33" y="72" width="54" height="38" rx="9" fill="#6a4fd0" />
        <path d="M41 83h38" stroke="#b9a8f6" strokeWidth="4" strokeLinecap="round" />
      </>
    ),
  },
  {
    id: "plant", name: "House plant", about: "Water it once a week", price: 29, sold: 890,
    drawn: (
      <>
        <path d="M60 90C40 78 22 62 18 34c26 4 42 26 42 56z" fill="#4f9d63" />
        <path d="M60 90c20-12 38-28 42-56-26 4-42 26-42 56z" fill="#3c8450" />
        <path d="M60 92C44 62 44 30 60 2c16 28 16 60 0 90z" fill="#6cba7f" />
        <path d="M36 84h48l-7 36H43z" fill="#c9cdd4" />
        <path d="M33 80h54v11H33z" fill="#a9afb9" />
      </>
    ),
  },
];

export const thing = (id: ThingId) => THINGS.find((t) => t.id === id)!;

/** One thing of the shop, as wide as its class says. */
export function Drawn({ id, className = "" }: { id: ThingId; className?: string }) {
  return <svg aria-hidden viewBox="0 0 120 120" className={className}>{thing(id).drawn}</svg>;
}
