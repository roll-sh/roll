/**
 * The part of the code client every page carries: who the token is (`info`), its owners, their
 * repositories (the projects sidebar, Home and the canvas list), making the first owner, and the
 * code routes' loaders' early GETs (route definitions load with every page). A
 * bundle keeps a module whole, so this is its own file: `code-api.ts`, the rest of the client,
 * loads with the code pages. Same call layer (code-call.ts), same answers.
 */

import type { CodeInfo, Owner, OwnerKind, Repo } from "./code-api";
import { codeCall } from "./code-call";
import { getToken, requestSignIn } from "./code-token";
import { ROLL_API } from "./roll-api";

const { call, prefetch } = codeCall(ROLL_API, getToken, undefined, requestSignIn);

export const codeShell = {
  /** Start a page's GETs ahead of it (the code routes' loaders); `codeApi`'s calls take them up. */
  prefetch,
  info: () => call<CodeInfo>("GET", "/v1/code"),
  owners: () => call<Owner[]>("GET", "/v1/code/owners"),
  createOwner: (name: string, kind: OwnerKind, display_name?: string) => call<Owner>("POST", "/v1/code/owners", { name, kind, display_name }),
  repos: (owner?: string) => call<Repo[]>("GET", `/v1/code/repos${owner ? `?owner=${encodeURIComponent(owner)}` : ""}`),
};

/** What a token is, asked with that token (sign-in checks one before keeping it). */
export const codeInfoWith = (token: string) => codeCall(ROLL_API, token).call<CodeInfo>("GET", "/v1/code");
