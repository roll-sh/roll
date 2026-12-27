import { Activity, Download, GitBranch, History, LayoutDashboard, Settings2, SquareTerminal, Table2 } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", icon: LayoutDashboard, also: "size spend reads writes latency" },
  { id: "tables", name: "Tables", icon: Table2, also: "keyspaces columns rows data schema structure" },
  { id: "cql", name: "CQL", icon: SquareTerminal, also: "query console shell editor", needs: "contents" },
  { id: "branches", name: "Branches", icon: GitBranch, also: "copy reset compare differs" },
  { id: "backups", name: "Backups", icon: History, more: true, also: "restore go back in time history yesterday undo" },
  { id: "activity", name: "Activity", icon: Activity, more: true, also: "slow queries connected clients warnings" },
  { id: "imports", name: "Import", icon: Download, more: true, also: "copy from another cluster cassandra backup sstables", needs: "manage" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "sleep name password read only delete who can hidden columns mask engine version id" },
];
