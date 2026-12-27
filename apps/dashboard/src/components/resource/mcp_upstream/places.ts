import { ArrowLeftRight, LayoutDashboard, Settings2, Users, Wrench } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", icon: LayoutDashboard, also: "sign in connect" },
  { id: "tools", name: "Tools", icon: Wrench, also: "allow changed prompts resources definition" },
  { id: "calls", name: "Calls", icon: ArrowLeftRight, also: "failed recordings log" },
  { id: "people", name: "People", icon: Users, also: "signed in connections", needs: "manage" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "limits privacy recording hook remove" },
];
