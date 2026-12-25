import { CircleDot, Settings2 } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", also: "landed landings apps deployed main green red" },
  { id: "code", name: "Code", href: (ref) => "/" + ref, also: "files readme" },
  { id: "changes", name: "Pull requests", href: (ref) => `/${ref}/changes`, also: "changes reviews" },
  { id: "ci", name: "CI", href: (ref) => `/${ref}/ci`, also: "checks runs" },
  { id: "issues", name: "Issues", icon: CircleDot, more: true, href: (ref) => `/${ref}/work`, also: "work milestones" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "name visibility landing reviews webhooks collaborators delete" },
];
