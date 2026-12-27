import { History, LayoutDashboard, Settings2, SquareTerminal, Table2 } from "lucide-react";
import type { Place } from "../page";

/** roll sqlite's and roll mysql's: the same places, as they're the same kind of thing. */
export const places: readonly Place[] = [
  { id: "overview", name: "Overview", icon: LayoutDashboard, also: "connect queries rows cost branches" },
  { id: "tables", name: "Tables", icon: Table2, also: "rows columns data schema" },
  { id: "sql", name: "SQL", icon: SquareTerminal, also: "query console editor", needs: "contents" },
  { id: "past", name: "Restore and branches", icon: History, more: true, also: "backups go back in time history copy" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "history people who can tokens users passwords delete id" },
];
