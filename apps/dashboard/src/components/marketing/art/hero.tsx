import type { ReactNode } from "react";
import { PreviewsHero } from "./hero-build";
import { NosqlHero, SearchHero } from "./hero-data";
import { QueuesHero, StreamsHero } from "./hero-messaging";
import { AccessHero, GatewayHero } from "./hero-platform";

/** Each product's picture on its own page. A product without one shows its card's drawing instead. */
export const HERO: Partial<Record<string, () => ReactNode>> = {
  nosql: NosqlHero,
  search: SearchHero,
  streams: StreamsHero,
  queues: QueuesHero,
  previews: PreviewsHero,
  access: AccessHero,
  gateway: GatewayHero,
};
