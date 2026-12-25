import { useState } from "react";
import { Check, Copy, X } from "lucide-react";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import { CLIENT_WHERE, mcpConfig, mcpUrl, type McpClient } from "@/lib/access-api";
import { registryUrl } from "@/lib/mcp-gateway-api";
import { useCopied } from "../top-row";
import { useOpenCard } from "../open";
import { Button } from "../states";

const clients: readonly (readonly [McpClient, string])[] = [
  ["claude-code", "Claude Code"],
  ["cursor", "Cursor"],
  ["codex", "Codex"],
  ["vscode", "VS Code"],
  ["claude-ai", "Claude"],
  ["other", "Other"],
];
/** An agent connects to roll once and has every server its person may use, this one among them. */
export function Ways() {
  const { card } = useOpenCard();
  const [client, pick] = useState<McpClient | "registry">("claude-code");
  const [copied, copy] = useCopied();
  const code = client === "registry" ? registryUrl() : mcpConfig(client, mcpUrl()).text;
  return (
    <>
      <div className="mu-ways" role="group" aria-label="Your agent">
        {[...clients, ["registry", "Registry"] as const].map(([id, name]) => (
          <button key={id} className="rp-place" aria-pressed={id === client} onClick={() => pick(id)}>
            {name}
          </button>
        ))}
      </div>
      <div className="mu-code">
        <pre>{code}</pre>
        <Button onClick={() => copy(code)}>
          {copied ? <Check /> : <Copy />}
          {copied ? "Copied" : "Copy"}
        </Button>
      </div>
      <p className="mu-quiet">{client === "registry" ? "For editors that take a list of MCP servers by its address, as VS Code and Copilot do." : CLIENT_WHERE[client]}</p>
      <p className="mu-quiet">An agent connects to roll once. {card.name}&apos;s tools are then in its list, beside your project&apos;s own.</p>
    </>
  );
}

export function Connect() {
  return (
    <Popover>
      <PopoverTrigger className="rp-button" data-main="">
        Connect
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={10} className="mu-connect">
        <div>
          <header>
            <PopoverTitle render={<h2 />}>Connect your agent</PopoverTitle>
            <PopoverClose className="rp-place rp-more" aria-label="Close">
              <X />
            </PopoverClose>
          </header>
          <Ways />
        </div>
      </PopoverPopup>
    </Popover>
  );
}
