import { Settings2 } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", also: "size storage requests traffic branches spend" },
  { id: "files", name: "Files", also: "folders objects find upload trash deleted" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "public private keys links versions lifecycle cors events website delete" },
];
