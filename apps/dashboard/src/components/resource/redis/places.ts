import { History, KeyRound, LayoutDashboard, Settings2, SquareTerminal } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", icon: LayoutDashboard, also: "memory commands connections spend" },
  { id: "keys", name: "Keys", icon: KeyRound, also: "values data browse" },
  { id: "console", name: "Console", icon: SquareTerminal, also: "command redis-cli run", needs: "contents" },
  { id: "past", name: "Restore and branches", icon: History, more: true, also: "backups go back in time history copy" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "memory limit sleep password people who can replicas delete id" },
];
