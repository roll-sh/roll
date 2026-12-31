import type { CSSProperties } from "react";
import { GitHubMark, type Glyph } from "@/components/agents/brand-icons";
import { GeminiLogo, GrokLogo, MuseLogo } from "@/components/agents/provider-logos";
import { ClaudeLogo, OpenAILogo } from "@/components/agents/provider-marks";

/** The lower two logos stay outside the row of buttons, however narrow the page (`--low`, in `Sky`, is their height). */
const BESIDE = "min(20%, calc(50% - 23.5rem))";

/**
 * Subscriptions the model gateway signs in to (docs/code/gateway.md, "Subscriptions"), and where
 * each floats around the words on a wide screen: from the left or right edge, from the top, its
 * size in rem and its tilt. Narrower screens line them up above the headline.
 */
const PLANS: { name: string; Icon: Glyph; ink: string; side: "left" | "right"; x: string; y: string; size: number; tilt: number }[] = [
  { name: "Meta", Icon: MuseLogo, ink: "text-(--logo-meta)", side: "left", x: "1%", y: "-14%", size: 3.5, tilt: 7 },
  { name: "Claude", Icon: ClaudeLogo, ink: "text-(--logo-claude)", side: "left", x: "6.5%", y: "46%", size: 5.25, tilt: -8 },
  { name: "Gemini", Icon: GeminiLogo, ink: "text-(--logo-google) [&_path]:fill-current", side: "left", x: BESIDE, y: "var(--low)", size: 4, tilt: 6 },
  { name: "GitHub Copilot", Icon: GitHubMark, ink: "text-fg", side: "right", x: BESIDE, y: "var(--low)", size: 4, tilt: -6 },
  { name: "ChatGPT", Icon: OpenAILogo, ink: "text-(--logo-chatgpt)", side: "right", x: "6.5%", y: "46%", size: 5.25, tilt: 8 },
  { name: "Grok", Icon: GrokLogo, ink: "text-fg", side: "right", x: "1%", y: "-14%", size: 3.5, tilt: -7 },
];

/** The logos in the sky, each drifting on its own time. They pause with the demo. */
export function Sky() {
  return (
    <ul aria-label="Subscriptions you can bring" className="mb-8 flex items-center justify-center gap-[2.4vw] sm:gap-5 lg:pointer-events-none lg:absolute lg:inset-0 lg:mb-0 lg:block lg:[--low:94%] xl:[--low:80%]">
      {PLANS.map(({ name, Icon, ink, side, x, y, size, tilt }, i) => (
        <li
          key={name}
          className="max-lg:odd:translate-y-1.5 max-lg:even:-translate-y-1.5 lg:absolute lg:top-(--y) lg:right-(--right) lg:left-(--left)"
          style={{ "--y": y, "--left": side === "left" ? x : "auto", "--right": side === "right" ? x : "auto", "--size": `${size}rem` } as CSSProperties}
        >
          <span data-a="" className="stage-drift block" style={{ animationDuration: `${6.5 + i * 0.7}s`, animationDelay: `${-i * 1.9}s` }}>
            <span
              role="img" aria-label={name}
              className="grid size-[min(11.5vw,3.25rem)] place-items-center rounded-[24%] border border-line-2 bg-panel lg:size-(--size)"
              style={{ rotate: `${tilt}deg` }}
            >
              <Icon className={`size-1/2 ${ink}`} />
            </span>
          </span>
        </li>
      ))}
    </ul>
  );
}
