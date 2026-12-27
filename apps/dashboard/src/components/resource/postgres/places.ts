import { Gauge, GitBranch, History, LayoutDashboard, ListChecks, Settings2, SquareTerminal, Table2 } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", icon: LayoutDashboard, also: "size connections spend" },
  { id: "branches", name: "Branches", icon: GitBranch, also: "copy preview new branch reset delete sleep wake" },
  { id: "queries", name: "Queries", icon: Gauge, also: "slow activity running" },
  { id: "advice", name: "Advice", icon: ListChecks, also: "missing unused index primary key vacuum faster smaller improve", needs: "contents" },
  { id: "tables", name: "Tables", icon: Table2, also: "rows columns data" },
  { id: "sql", name: "SQL", icon: SquareTerminal, also: "query console editor", needs: "contents" },
  { id: "backups", name: "Backups", icon: History, more: true, also: "restore go back in time history" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "size compute sleep people who can delete id" },
];
