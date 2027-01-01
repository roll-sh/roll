import { BotAvatar } from "@/components/bots/bot-avatar";
import type { BotColor } from "@/lib/bot-color";

/** A company's crawlers look alike: the same colour, and a build each. */
const COLOR: Record<string, BotColor> = { OpenAI: "green", Anthropic: "red", Google: "blue", Apple: "slate", Meta: "sky", Amazon: "yellow", Perplexity: "teal", Mistral: "pink", DuckDuckGo: "lime", "Common Crawl": "violet", Microsoft: "sky" };

export function CrawlerHead({ token, owner, size = 40, out, className }: { token: string; owner: string; size?: number; out?: boolean; className?: string }) {
  return <BotAvatar owner="crawlers" handle={token} avatar={{ kind: "generated", seed: `${owner}-${token}`, color: COLOR[owner] ?? "slate" }} size={size} waiting={out} look={false} className={className} />;
}
