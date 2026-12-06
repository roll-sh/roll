/** The tabs of the bots' pages, in the address (`?tab=`). A route checks them against its own list: its search check imports no module. */
export type BotPageTab = "sessions" | "chat" | "instructions" | "memory" | "settings" | "audit";

export type OwnerTab = "pay" | "pool" | "you" | "seats" | "audit";
