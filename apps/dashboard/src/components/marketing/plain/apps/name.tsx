import { useState, type CSSProperties } from "react";
import { DitherScape } from "../../dither-scape";
import { Ending } from "../kit";

/** As `roll up` names an app after its folder (crates/roll-cli/src/apps.rs). */
const tidy = (s: string) => s.toLowerCase().replace(/[^a-z0-9-]/g, "-").replace(/^-+/, "").slice(0, 32);

/** The page's end: the address your own app would have. */
export function Name() {
  const [name, setName] = useState("");
  return (
    <Ending
      title="What’s yours called?"
      above={
        <label className="pl-name" style={{ "--n": Math.max(name.length, 8) + 13 } as CSSProperties}>
          <span className="sr-only">Your app’s name</span>
          <input value={name} onChange={(e) => setName(tidy(e.target.value))} placeholder="your-app" size={Math.max(name.length, 8)} spellCheck={false} autoComplete="off" autoCapitalize="off" />
          <span>.up.roll.site</span>
        </label>
      }
    >
      <div aria-hidden className="relative mt-10 h-[22rem] [mask-image:linear-gradient(to_bottom,transparent,black_35%)] sm:h-[28rem]"><DitherScape /></div>
    </Ending>
  );
}
