import { useState } from "react";
import { ClaudeLogo, CursorLogo, OpenAILogo } from "@/components/agents/provider-marks";
import { copyPlain } from "@/lib/clipboard";
import { AGENT_PROMPT } from "@/lib/marketing";

const AGENTS = [
  { Icon: ClaudeLogo, ink: "text-(--logo-claude)" },
  { Icon: OpenAILogo, ink: "text-(--logo-chatgpt)" },
  { Icon: CursorLogo, ink: "text-fg" },
];

/** Copies the sentence someone pastes into their coding agent, which gives them a link to sign in and sets roll up. */
export function AgentSetup({ className }: { className: string }) {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    void copyPlain(AGENT_PROMPT).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 2400);
    }, () => {});
  };
  return (
    <button type="button" title="Copy a prompt for your coding agent" onClick={copy} className={className}>
      <span aria-hidden className="isolate mr-2.5 flex -space-x-[5px]">
        {AGENTS.map(({ Icon, ink }, i) => (
          <span key={ink} className="grid size-[26px] place-items-center rounded-full bg-line ring-[1.5px] ring-panel" style={{ zIndex: AGENTS.length - i }}>
            <Icon className={`size-3.5 ${ink}`} />
          </span>
        ))}
      </span>
      {/* Both texts keep their place, so the button doesn't change its width. */}
      <span className="grid" aria-live="polite">
        <span className={`col-start-1 row-start-1 transition-opacity duration-200 ${copied ? "invisible opacity-0" : ""}`}>Set up with AI</span>
        <span className={`col-start-1 row-start-1 transition-opacity duration-200 ${copied ? "" : "invisible opacity-0"}`}>Prompt copied</span>
      </span>
    </button>
  );
}
