/**
 * A person's chat identities (`code-control/src/chatops/product.rs`, `/v1/code/chat/links…`): a
 * Slack or Discord user of one of roll code's installs, linked to the signed-in person's account
 * so a button they press in chat acts as them (docs/code/chatops.md, "Other products' cards").
 * Their session only: these calls never carry a token, and the server refuses one.
 */

import { withSession } from "./code-token";
import { ROLL_API } from "./roll-api";

export type ChatLinkPlatform = "slack" | "discord";

/** What a link from chat would tie to the account: shown before the person confirms. */
export interface ChatLinkCode {
  platform: ChatLinkPlatform;
  /** The workspace's or server's name. */
  team: string;
  /** The chat user's id there, and their name as the platform gave it. */
  user: string;
  user_name: string;
}

/** A linked chat identity (`chl_…`). */
export interface ChatLink {
  id: string;
  platform: ChatLinkPlatform;
  team: string;
  user: string;
  linked_at: number;
}

const enc = encodeURIComponent;

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const res = await fetch(
    `${ROLL_API}${path}`,
    withSession({ method, headers: body === undefined ? {} : { "content-type": "application/json" }, body: body === undefined ? undefined : JSON.stringify(body), cache: "no-store" }),
  );
  const raw = await res.text();
  let data: unknown = null;
  try {
    data = raw ? JSON.parse(raw) : null;
  } catch {
    data = null;
  }
  if (!res.ok) throw new Error((data as { error?: string } | null)?.error ?? `${res.status} ${res.statusText}`);
  return data as T;
}

export const chatLinksApi = {
  /** What `code` (from the link roll gave the person in chat) would link; 404 once used or after 15 minutes. */
  preview: (code: string) => call<ChatLinkCode>("GET", `/v1/code/chat/link-codes/${enc(code)}`),
  /** Link it to the signed-in person. The code works once. */
  link: (code: string) => call<ChatLink>("POST", "/v1/code/chat/links", { code }),
  mine: () => call<ChatLink[]>("GET", "/v1/code/chat/links"),
  /** Presses from that chat user do nothing again. */
  unlink: (id: string) => call<null>("DELETE", `/v1/code/chat/links/${enc(id)}`),
};
