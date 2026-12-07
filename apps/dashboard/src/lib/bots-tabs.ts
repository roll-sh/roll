/** A bot's panes in the address of its expanded page (`?tab=`; Now when there's none). A route checks them against its own list: its search check imports no module. Mirrors `PanelTab` (bots-panel.ts). */
export type BotPageTab = "now" | "sessions" | "instructions" | "memory" | "settings" | "audit";

export type OwnerTab = "pay" | "pool" | "you" | "seats" | "audit";
