import { Settings2 } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", also: "sign in connect" },
  { id: "tools", name: "Tools", also: "allow changed prompts resources definition" },
  { id: "calls", name: "Calls", also: "failed recordings log" },
  { id: "people", name: "People", also: "signed in connections", needs: "manage" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "limits privacy recording hook remove" },
];
