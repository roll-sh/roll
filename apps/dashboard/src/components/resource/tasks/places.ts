import { BookOpen, CalendarClock, CircleAlert, Inbox, LayoutDashboard, Play, Radio, Settings2, SquareFunction } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", icon: LayoutDashboard, also: "chart next up" },
  { id: "runs", name: "Runs", icon: Play, also: "running waiting done canceled steps cancel" },
  { id: "schedules", name: "Schedules", icon: CalendarClock, also: "cron next timer" },
  { id: "failed", name: "Failed", icon: CircleAlert, also: "dead letters errors retry dlq" },
  { id: "functions", name: "Functions", icon: SquareFunction, more: true, titled: true, also: "pause limits triggers workflows" },
  { id: "events", name: "Events", icon: Radio, more: true, titled: true, also: "sent triggers" },
  { id: "messages", name: "Messages", icon: Inbox, more: true, also: "queues topics publish http deliveries" },
  { id: "opened", name: "Opened contents", icon: BookOpen, more: true, titled: true, also: "who read audit" },
  { id: "settings", name: "Settings", icon: Settings2, more: true, also: "apps api keys signing keys workers curl cost" },
];
