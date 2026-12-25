import { BookOpen, Cable, Settings2 } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", also: "chart traffic spend" },
  { id: "queues", name: "Queues", also: "messages waiting dead letters failed consumers readers purge" },
  { id: "routing", name: "Routing", also: "exchanges bindings routing keys topics" },
  { id: "connections", name: "Connections", icon: Cable, more: true, also: "clients channels disconnect" },
  { id: "opened", name: "Opened messages", icon: BookOpen, more: true, titled: true, also: "who read audit" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "logins users policies rules move rabbitmq definitions delete" },
];
