import { useReducedMotion } from "@roll/brand";
import { RefreshCw } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { alphabet, bits, inTerminal, make, strength, timeToGuess, type Kind, type Recipe } from "@/lib/tools/secret";
import { words } from "@/lib/tools/words/secret-generator";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { useHash } from "./hash";
import { Asked, Copy, Mistakes, Pick, Read, Slide, Switch, ToolPage } from "./kit";
import "./secret.css";

const KINDS: readonly (readonly [Kind, string])[] = [["password", "Password"], ["hex", "Hex key"], ["base64", "Base64 key"], ["base64url", "Base64url key"], ["uuid4", "UUID v4"], ["uuid7", "UUID v7"]];
const SIZE: Record<Kind, number> = { password: 24, hex: 32, base64: 32, base64url: 32, uuid4: 16, uuid7: 16 };

/** Characters it will have, before there is one: the server never makes a secret. */
const long = (r: Recipe) => (r.kind === "password" ? r.size : r.kind === "hex" ? r.size * 2 : r.kind.startsWith("uuid") ? 36 : r.kind === "base64" ? Math.ceil(r.size / 3) * 4 : Math.ceil((r.size * 4) / 3));

/** The value as wheels that stop one after another, left to right. */
function Wheels({ value, size, turn }: { value: string | null; size: number; turn: number }) {
  const ref = useRef<HTMLOutputElement>(null);
  const reduced = useReducedMotion();
  useEffect(() => {
    const el = ref.current;
    if (!el || !value || reduced || !turn) return;
    const chars = [...value];
    const began = performance.now();
    let frame = 0;
    const spin = (t: number) => {
      const stopped = ((t - began) / 420) * chars.length;
      el.textContent = chars.map((c, i) => (i < stopped || c === "-" ? c : value[(i * 7 + Math.floor(t / 40)) % value.length])).join("");
      if (stopped < chars.length) frame = requestAnimationFrame(spin);
    };
    frame = requestAnimationFrame(spin);
    return () => {
      cancelAnimationFrame(frame);
      el.textContent = value;
    };
  }, [value, turn, reduced]);
  return <output ref={ref} aria-label="Your new secret" className="tl-wheels" data-long={size > 50 || undefined} data-blank={!value || undefined}>{value ?? "•".repeat(size)}</output>;
}

const MARKS: readonly (readonly [number, string])[] = [[0, ""], [50, "Weak"], [72, "Login"], [128, "Any key"], [256, "AES-256"]];

export function SecretPage() {
  const [recipe, setRecipe] = useState<Recipe>({ kind: "base64", size: 32, symbols: false, clear: false });
  const [made, setMade] = useState<{ value: string; turn: number } | null>(null);
  useEffect(() => setMade((was) => ({ value: make(recipe), turn: (was?.turn ?? -1) + 1 })), [recipe]);
  // What was chosen, never what was made.
  useHash({ make: recipe.kind, size: String(recipe.size), ...(recipe.symbols && { symbols: "1" }), ...(recipe.clear && { clear: "1" }) }, (was) => {
    const kind = KINDS.find(([k]) => k === was.get("make"))?.[0];
    if (!kind) return;
    const size = Math.round(Number(was.get("size")));
    setRecipe({ kind, size: size >= 8 && size <= 128 ? size : SIZE[kind], symbols: was.get("symbols") === "1", clear: was.get("clear") === "1" });
  });
  const again = () => setMade((was) => ({ value: make(recipe), turn: (was?.turn ?? 0) + 1 }));

  const b = bits(recipe);
  const at = Math.min(100, (b / 256) * 100);
  const uuid = recipe.kind.startsWith("uuid");

  return (
    <ToolPage slug="secret-generator" words={words} hue="var(--kind-secrets-mark)">
      <div className={`${WRAP} tl-secret`}>
        <Pick label="What to make" of={KINDS} at={recipe.kind} pick={(kind) => setRecipe({ ...recipe, kind, size: SIZE[kind] })} className="justify-center" />
        <div className="tl-safe">
          <Wheels value={made?.value ?? null} size={long(recipe)} turn={made?.turn ?? 0} />
          <div className="mt-7 flex flex-wrap justify-center gap-2">
            <button type="button" onClick={again} className={`tl-button tl-main h-11! px-5! text-[14px]! ${FOCUS}`}><RefreshCw size={15} strokeWidth={1.75} />Make another</button>
            <Copy secret text={() => made?.value ?? ""} className="h-11! px-5! text-[14px]!" />
            <Copy secret label="Copy ten" text={() => Array.from({ length: 10 }, () => make(recipe)).join("\n")} className="h-11! px-5! text-[14px]!" />
          </div>
        </div>

        <div className="tl-secret-under">
          <div className="space-y-5">
            {uuid ? (
              <p className="text-[14px] leading-relaxed text-muted">{recipe.kind === "uuid7" ? "The first 12 characters are the time it was made, in milliseconds." : "The 4 in the third group says it’s a version 4."} A UUID always has 36 characters, so there’s nothing to set.</p>
            ) : (
              <>
                <Slide label={recipe.kind === "password" ? "Characters" : "Bytes"} value={recipe.size} min={8} max={recipe.kind === "password" ? 128 : 64} set={(size) => setRecipe({ ...recipe, size: Math.round(size) })} />
                {recipe.kind === "password" && (
                  <div className="flex flex-col gap-3">
                    <Switch on={recipe.symbols} set={(symbols) => setRecipe({ ...recipe, symbols })}>Symbols too, ! # % and others</Switch>
                    <Switch on={recipe.clear} set={(clear) => setRecipe({ ...recipe, clear })}>Leave out 0 and O, 1, l and I</Switch>
                  </div>
                )}
              </>
            )}
          </div>
          <div>
            <p className="text-[clamp(1.35rem,4.5vw,1.75rem)] leading-tight font-semibold tracking-[-0.035em]">{Math.round(b)} bits, {strength(b)}</p>
            <div aria-hidden className="tl-scale">
              <span style={{ width: `${at}%` }} />
              {MARKS.slice(1).map(([n, name]) => <i key={n} style={{ left: `${(n / 256) * 100}%` }} data-past={b >= n || undefined}>{name}</i>)}
            </div>
            <p className="mt-9 text-[14.5px] leading-relaxed text-muted">
              {recipe.kind === "password" ? `${recipe.size} characters, each one of ${alphabet(recipe).length}. ` : uuid ? "" : `${recipe.size} random bytes, written in ${long(recipe)} characters. `}
              At a million million guesses a second, half of all possibilities take <span className="text-fg">{timeToGuess(b)}</span>.
            </p>
          </div>
          <div className="min-w-0">
            <p className="text-[13.5px] text-muted">The same, in your own terminal</p>
            <pre tabIndex={0} aria-label="Command" className="tl-file mt-2 rounded-[10px] bg-panel-2 wrap-anywhere whitespace-pre-wrap">{inTerminal(recipe)}</pre>
            <Copy text={inTerminal(recipe)} label="Copy the command" className="mt-2.5" />
          </div>
        </div>
      </div>

      <div className="border-t border-line">
        <Read words={words} look="right" />
        <Mistakes words={words} look="text" />
        <Asked words={words} look="pairs" />
      </div>
    </ToolPage>
  );
}
