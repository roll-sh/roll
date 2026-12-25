import type { ResourceKind } from "@/lib/workspace-api";
import { KIND_LABEL } from "@/lib/workspace-resources";

/** How the line somebody asks in looks (ask.tsx), also while its code is still on its way (palette.tsx). */
export const askLine = "flex items-center gap-3 rounded-2xl border border-line-2 bg-panel/80 py-2 pr-2 pl-3 shadow-[0_8px_40px_-12px_rgba(0,0,0,0.6)] backdrop-blur focus-within:border-subtle";
export const askInput = "min-w-0 flex-1 bg-transparent text-[15px] outline-none placeholder:text-subtle disabled:opacity-60";
export const askButton = "grid size-8 place-items-center rounded-lg bg-fg text-bg";
/** What the line is called and says while it's empty: where there are agents to ask, and where it only goes places. */
export const goOrAsk = { name: "Go to or ask", hint: "Go to a project, a resource or a page, @ a bot, or ask roll" };
export const goOnly = { name: "Go to", hint: "Go to a project, a resource or a page" };
/** With a kind chosen, which stands before the line. */
export const goToOne = (kind: ResourceKind) => ({ name: `Find in ${KIND_LABEL[kind]}`, hint: "Find by name or project" });
