import { Cable, Columns2, FileKey, GitPullRequestArrow, History, KeyRound, Link2, Plug, RotateCw, Send, Server, Settings } from "lucide-react";
import type { Place } from "../page";

export const places: readonly Place[] = [
  { id: "overview", name: "Overview", icon: KeyRound, also: "keys values variables environments env" },
  { id: "connect", name: "Connect", icon: Plug, also: "github actions ci kubernetes docker terminal cli sdk token identity deploy use" },
  { id: "approvals", name: "Approvals", icon: GitPullRequestArrow, also: "requests review approve yes", more: true },
  { id: "machines", name: "Machines and CI", icon: Server, also: "identities tokens keys github oidc servers bootstrap let in", more: true, column: 1080, needs: "manage" },
  { id: "sources", name: "Sources", icon: Cable, also: "connections postgres mysql aws role google azure gateway vendor rotate dynamic github app snowflake ldap", more: true, column: 1080 },
  { id: "rotation", name: "Rotation", icon: RotateCw, also: "rotate schedule renew replace password managed expire", more: true, column: 1080 },
  { id: "keys", name: "Keys and certificates", icon: FileKey, also: "certificate tls ssl https domain ca mtls acme est ssh encryption transit sign", more: true, column: 1080 },
  { id: "compare", name: "Compare", icon: Columns2, also: "diff promote copy environments staging production missing across", more: true, column: 1080 },
  { id: "syncs", name: "Syncs", icon: Send, also: "send vercel cloudflare github aws parameter store secrets manager vault push", more: true, column: 1080 },
  { id: "links", name: "Links to outside", icon: Link2, also: "share shared request open somebody outside", more: true, column: 1080 },
  { id: "activity", name: "Activity", icon: History, also: "audit log history who read opened changed", more: true, column: 1080 },
  { id: "settings", name: "Settings", icon: Settings, also: "protect environments notify backup encryption kms required", more: true },
];
