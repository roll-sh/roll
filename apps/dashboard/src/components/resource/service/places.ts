import { ArchiveRestore, Bell, Braces, ChartNoAxesColumn, Clock, Code2, Database, FileSearch, Globe, History, Inbox, LayoutDashboard, ScrollText, Settings2, SquareTerminal } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", icon: LayoutDashboard, also: "up live state instances uses" },
  { id: "code", name: "Code", icon: Code2, some: true, needs: "contents", also: "function files edit source deploy request test try" },
  { id: "data", name: "Data", icon: Database, some: true, also: "tables collections queues rows documents queries sql saved links" },
  { id: "logs", name: "Logs", icon: ScrollText, also: "output requests build errors crash exit" },
  { id: "variables", name: "Variables", icon: Braces, also: "environment env secrets values" },
  { id: "deployments", name: "Deployments", icon: History, more: true, column: 1710, also: "releases roll back rollback builds history" },
  { id: "numbers", name: "Numbers", icon: ChartNoAxesColumn, more: true, column: 1710, also: "metrics slow routes latency p99 instances visitors analytics traffic page speed vitals csp slo goal disk profiles flame cold starts prometheus" },
  { id: "alerts", name: "Alerts", icon: Bell, more: true, column: 1710, also: "problems incidents monitoring uptime checks heartbeats silence quiet thresholds notify down" },
  { id: "queries", name: "Queries", icon: FileSearch, more: true, needs: "contents", also: "sql saved links postgres read" },
  { id: "jobs", name: "Jobs", icon: Clock, more: true, column: 1710, also: "cron schedule runs command once one-off task" },
  { id: "shell", name: "Shell", icon: SquareTerminal, more: true, column: 1710, also: "terminal ssh console exec files upload download sandbox" },
  { id: "backups", name: "Backups", icon: ArchiveRestore, more: true, column: 1710, also: "restore volume disk files snapshot copy seed staging" },
  { id: "forms", name: "Forms", icon: Inbox, some: true, more: true, column: 1710, also: "messages contact submissions sent people" },
  { id: "domains", name: "Domains", icon: Globe, more: true, column: 1710, also: "address hostname dns certificate" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "source build size cpu memory health delete" },
];
