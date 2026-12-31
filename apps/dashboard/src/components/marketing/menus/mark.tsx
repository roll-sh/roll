import type { ReactNode } from "react";
import { ClaudeLogo, OpenAILogo } from "@/components/agents/provider-marks";
import { Face } from "@/components/resource/face";
import type { CardKind } from "@/components/resource/page";
import { botFace } from "@/lib/bot-face";
import { hexPath } from "@/lib/bot-hex";

const KIND: Record<string, CardKind> = { postgres: "postgres", redis: "redis", nosql: "nosql", search: "search", storage: "bucket", streams: "stream", queues: "queue", tasks: "tasks", apps: "service", code: "repo", secrets: "secrets", access: "mcp_upstream" };

/** A product's own colour, for a line or a ground that belongs to it. */
export const inkOf = (slug: string) =>
  slug === "postgres" ? "var(--kind-postgres)" : slug === "redis" ? "var(--kind-redis)" : slug === "agents" ? "var(--bot-violet)" : slug === "previews" ? "var(--family-build)" : slug === "gateway" ? "var(--logo-claude)" : `var(--kind-${KIND[slug]}-mark)`;

/** Kit, whose face stands for the agents. */
const KIT = botFace("bot:shape_lynx_dot", 100);

/**
 * A product's mark, the one the dashboard has for it. Three products have none there: the agents
 * are a bot, the gateway the models behind it, and a preview a window with a change in it.
 */
export function Mark({ slug, size = 24 }: { slug: string; size?: number }): ReactNode {
  // Its name is beside it: a logo mustn't say it again.
  if (KIND[slug]) return <span aria-hidden className="contents"><Face kind={KIND[slug]} size={size} /></span>;
  if (slug === "agents") {
    return (
      <svg aria-hidden viewBox="4 4 92 92" width={size} height={size} className="block shrink-0" style={{ scale: 1.12 }}>
        <g fill="var(--bot-violet)">
          {KIT.design.body && <path d={KIT.design.body} />}
          <path d={hexPath(100, KIT.design.profile)} />
        </g>
        {KIT.eyes.map((e) => (
          <rect key={e.x} x={e.x * 100} y={e.y * 100} width={e.w * 100} height={e.h * 100} rx={(Math.min(e.w, e.h) * 100) / 2} fill="var(--bot-violet-ink)" />
        ))}
      </svg>
    );
  }
  if (slug === "gateway") {
    return (
      <span aria-hidden className="relative block shrink-0" style={{ width: size, height: size }}>
        <ClaudeLogo className="absolute top-0 left-0 size-[60%] text-(--logo-claude)" />
        <OpenAILogo className="absolute right-0 bottom-0 size-[60%] text-fg" />
      </span>
    );
  }
  return (
    <svg aria-hidden viewBox="0 0 24 24" width={size} height={size} className="block shrink-0" fill="var(--family-build)">
      <path fillRule="evenodd" d="M4 2h16a3 3 0 0 1 3 3v14a3 3 0 0 1-3 3H4a3 3 0 0 1-3-3V5a3 3 0 0 1 3-3Zm.6 6.6v9c0 .5.4.9.9.9h13c.5 0 .9-.4.9-.9v-9Z" />
      <path d="M10 10.6c0-.8.9-1.3 1.6-.8l4 2.8c.6.4.6 1.2 0 1.6l-4 2.8c-.7.5-1.6 0-1.6-.8Z" />
    </svg>
  );
}
