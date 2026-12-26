import { History, Settings2 } from "lucide-react";
import type { Place } from "../page";

/** roll sqlite's and roll mysql's: the same places, as they're the same kind of thing. */
export const places: readonly Place[] = [
  { id: "overview", name: "Overview", also: "connect queries rows cost branches" },
  { id: "tables", name: "Tables", also: "rows columns data schema" },
  { id: "sql", name: "SQL", also: "query console editor", needs: "contents" },
  { id: "past", name: "Restore and branches", icon: History, more: true, also: "backups go back in time history copy" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "history people who can tokens users passwords delete id" },
];
