import { logos } from "@/lib/logos";
import type { Glyph } from "../agents/brand-icons";
import { ClaudeLogo, CursorLogo, GeminiLogo, logo, OpenAILogo } from "../agents/provider-marks";

const MARKS: [RegExp, Glyph][] = [
  [/claude/i, ClaudeLogo],
  [/cursor/i, CursorLogo],
  [/codex|chatgpt|openai/i, OpenAILogo],
  [/gemini/i, GeminiLogo],
  // `brand-icons.tsx` has it too, with marks no card shows.
  [/github/i, logo("0 0 24 24", [logos.github])],
];

/** The mark of an agent, by what it calls itself. Only a picture: a name is the client's own claim. */
export const agentMark = (name: string): Glyph | undefined => MARKS.find(([re]) => re.test(name))?.[1];
