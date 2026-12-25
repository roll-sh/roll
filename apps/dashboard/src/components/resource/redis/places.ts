import { History, Settings2, Turtle } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", also: "memory commands connections spend" },
  { id: "keys", name: "Keys", also: "values data browse" },
  { id: "console", name: "Console", also: "command redis-cli run", needs: "contents" },
  { id: "slow", name: "Slow commands", icon: Turtle, more: true, also: "slowlog latency" },
  { id: "past", name: "Restore and branches", icon: History, more: true, also: "backups go back in time history copy" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "memory limit sleep password people who can replicas delete id" },
];
