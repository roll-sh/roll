import { BookOpen, Layers, LayoutDashboard, Settings2, Users } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", icon: LayoutDashboard, also: "chart traffic spend" },
  { id: "topics", name: "Topics", icon: Layers, also: "messages records partitions send read" },
  { id: "groups", name: "Groups", icon: Users, also: "consumers readers lag behind stuck offsets" },
  { id: "opened", name: "Opened messages", icon: BookOpen, more: true, titled: true, also: "who read audit" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "keys limits retention delete" },
];
