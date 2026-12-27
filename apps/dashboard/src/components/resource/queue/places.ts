import { BookOpen, Cable, Inbox, LayoutDashboard, Settings2, Waypoints } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", icon: LayoutDashboard, also: "chart traffic spend" },
  { id: "queues", name: "Queues", icon: Inbox, also: "messages waiting dead letters failed consumers readers purge" },
  { id: "routing", name: "Routing", icon: Waypoints, also: "exchanges bindings routing keys topics" },
  { id: "connections", name: "Connections", icon: Cable, more: true, also: "clients channels disconnect" },
  { id: "opened", name: "Opened messages", icon: BookOpen, more: true, titled: true, also: "who read audit" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "logins users policies rules move rabbitmq definitions delete" },
];
