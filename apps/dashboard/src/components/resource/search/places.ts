import { ChartNoAxesColumn, Database, Gauge, GitBranch, History, LayoutDashboard, Settings, SquareTerminal, TextSearch, Wrench } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", icon: LayoutDashboard, also: "size spend searches latency errors stored" },
  { id: "indexes", name: "Indexes", icon: Database, also: "indices fields mapping documents data streams templates import sample yellow health analyze analyzer tokens why isn't it found" },
  { id: "console", name: "Console", icon: SquareTerminal, also: "query request dev tools editor curl es|ql sql profile", needs: "manage" },
  { id: "branches", name: "Branches", icon: GitBranch, also: "copy deleted bring back" },
  { id: "discover", name: "Discover", icon: ChartNoAxesColumn, more: true, also: "logs events over time histogram kql dql esql ppl live tail saved searches export csv surrounding documents field values" },
  { id: "searches", name: "Searches", icon: TextSearch, more: true, also: "what people search for found nothing no results words typed synonyms rules analytics relevance clicks a/b tests judgments" },
  { id: "slow", name: "Slow searches", icon: Gauge, more: true, also: "why is it slow log performance latency p99 requests errors 429 refused threshold writes" },
  { id: "tools", name: "Tools", icon: Wrench, more: true, also: "playground compare relevance semantic hybrid explain score chat ask inference models embeddings connectors stream postgres website crawler ingest pipelines watcher watches snapshots repositories slm" },
  { id: "backups", name: "Backups", icon: History, more: true, also: "restore go back in time history yesterday undo snapshots daily copies" },
  { id: "settings", name: "Settings", icon: Settings, more: true, also: "protected keys password api key users networks ip allowlist cors browser origins limits spend cap sleep history remote clusters audit log alerts webhook prometheus grafana datadog otlp export metrics version delete" },
];
