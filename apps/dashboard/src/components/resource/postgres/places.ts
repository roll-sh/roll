import { History, Settings2 } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", also: "branches size connections spend" },
  { id: "queries", name: "Queries", also: "slow activity running" },
  { id: "tables", name: "Tables", also: "rows columns data" },
  { id: "sql", name: "SQL", also: "query console editor", needs: "contents" },
  { id: "backups", name: "Backups", icon: History, more: true, also: "restore go back in time history" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "size compute sleep people who can delete id" },
];
