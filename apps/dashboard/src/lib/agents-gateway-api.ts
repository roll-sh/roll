/**
 * The model gateway's plan on the relay (docs/code/gateway.md): what `agents-api` builds into every
 * page's agents client. The gateway's settings, checks and usage (`agents-gateway.ts`) load only with
 * the screens that show them.
 */

import {
  gatewayAccountD,
  gatewayKeyMadeD,
  gatewayMeD,
  gatewayMovedD,
  gatewayPlanD,
  gatewaySigninD,
  gatewaySigninStatusD,
  type GatewayAccount,
  type GatewayJoin,
  type GatewayKeyMade,
  type GatewayKeyNew,
  type GatewayMe,
  type GatewayMoved,
  type GatewayPlan,
  type GatewaySignin,
  type GatewaySigninStatus,
  type KeyLimits,
  type MachineId,
  type SealedSecret,
  type SigninFlow,
  type SubscriptionProvider,
} from "./agents-api";
import type { Call } from "./automations-api";
import { ApiError } from "./code-call";
import { array, decode, int, obj, optional, str } from "./decode";

const enc = encodeURIComponent;

/** Once claimed, client_id points at the guest's own key. Only creation returns a token. */
export interface GatewayLink {
  id: string;
  name: string;
  expires_at: number;
  client_id?: string;
}

const linkD = obj<GatewayLink>({ id: str, name: str, expires_at: int, client_id: optional(str) });
const createdD = obj<{ link: GatewayLink; token: string }>({ link: linkD, token: str });

export interface GatewayLinksApi {
  list(owner: string): Promise<GatewayLink[]>;
  create(owner: string, guest: { name: string; limits: KeyLimits; enable_public?: boolean }): Promise<{ link: GatewayLink; token: string }>;
  revoke(owner: string, id: string): Promise<void>;
}

/** The owner's gateway plan (owner only: agent tokens get a 403). `get` answers `null` before one is set. */
export interface GatewayApi {
  /** Guest links need a public relay. The in-memory demo has none. */
  guestLinks?: GatewayLinksApi;
  get(owner: string): Promise<GatewayPlan | null>;
  /** Set the plan (host, URLs, toggles, the notice's acknowledgement). Changing the host while machines use it is refused. */
  save(owner: string, plan: GatewayPlan): Promise<GatewayPlan>;
  /** Forget the plan (members first: `leave` each). */
  remove(owner: string): Promise<void>;
  /** Join a machine: the relay asks the host for its key, sealed to the machine, and sets it there. */
  join(owner: string, join: GatewayJoin): Promise<void>;
  /** The machine stops using it: its endpoint goes and its client key is revoked. */
  leave(owner: string, machine: MachineId): Promise<void>;
  /**
   * Run the gateway on `to` from now on, with its settings, accounts and keys (sealed from the old
   * machine to `to`; docs/code/gateway.md, "Moving it"). Members join again; the old machine forgets it.
   */
  move(owner: string, to: MachineId): Promise<GatewayMoved>;
  /** The public address on or off (docs/code/gateway.md, "The public address"); the first time makes its slug. */
  setPublic(owner: string, on: boolean): Promise<GatewayPlan>;
  /** A key for the public address, sealed to the browser's one-time `seal_key`: opened here, shown once. */
  newKey(owner: string, key: GatewayKeyNew): Promise<GatewayKeyMade>;
  /** Revoke a public key: refused at the address from the next request. */
  revokeKey(owner: string, client: string): Promise<void>;
  /**
   * "Your model access" (docs/code/gateway.md): the asker's own page on `owner`'s gateway, for the
   * owner, its admins and its members. `null`: `owner` has no gateway.
   */
  me(owner: string): Promise<GatewayMe | null>;
  /** A sign-in of the asker's own on the gateway's machine (theirs to pause and remove). */
  signinStart(owner: string, provider: SubscriptionProvider, flow?: SigninFlow): Promise<GatewaySignin>;
  signinStatus(owner: string, id: string): Promise<GatewaySigninStatus>;
  /** The pasted address, already sealed to the gateway's machine in this browser. */
  signinFinish(owner: string, id: string, sealed: SealedSecret): Promise<GatewaySigninStatus>;
  signinCancel(owner: string, id: string): Promise<void>;
  /** Rest an account they connected (no request goes to it), or put it back in the turn. */
  pauseAccount(owner: string, account: string, paused: boolean): Promise<GatewayAccount>;
  removeAccount(owner: string, account: string): Promise<void>;
}

/** `GatewayApi` over the relay. */
export function createGatewayApi(call: Call): GatewayApi {
  const base = (owner: string) => `/v1/code/agents/${enc(owner)}/gateway`;
  return {
    guestLinks: {
      list: async (owner) => decode(array(linkD), await call("GET", `${base(owner)}/links`)),
      create: async (owner, guest) => decode(createdD, await call("POST", `${base(owner)}/links`, guest)),
      revoke: async (owner, id) => {
        await call("DELETE", `${base(owner)}/links/${enc(id)}`);
      },
    },
    get: async (owner) => {
      const v = await call("GET", base(owner));
      return v === null || v === undefined || v === "" ? null : decode(gatewayPlanD, v);
    },
    save: async (owner, plan) => decode(gatewayPlanD, await call("PUT", base(owner), plan)),
    remove: async (owner) => {
      await call("DELETE", base(owner));
    },
    join: async (owner, join) => {
      await call("POST", `${base(owner)}/members`, join);
    },
    leave: async (owner, machine) => {
      await call("DELETE", `${base(owner)}/members/${enc(machine)}`);
    },
    move: async (owner, to) => decode(gatewayMovedD, await call("POST", `${base(owner)}/move`, { to })),
    setPublic: async (owner, on) => decode(gatewayPlanD, await call("PUT", `${base(owner)}/public`, { on })),
    newKey: async (owner, key) => decode(gatewayKeyMadeD, await call("POST", `${base(owner)}/keys`, key)),
    revokeKey: async (owner, client) => {
      await call("DELETE", `${base(owner)}/keys/${enc(client)}`);
    },
    me: async (owner) => {
      try {
        return decode(gatewayMeD, await call("GET", `${base(owner)}/me`));
      } catch (e) {
        if (e instanceof ApiError && e.status === 404) return null;
        throw e;
      }
    },
    signinStart: async (owner, provider, flow) => decode(gatewaySigninD, await call("POST", `${base(owner)}/signins`, { provider, ...(flow ? { flow } : {}) })),
    signinStatus: async (owner, id) => decode(gatewaySigninStatusD, await call("GET", `${base(owner)}/signins/${enc(id)}`)),
    signinFinish: async (owner, id, sealed) => decode(gatewaySigninStatusD, await call("POST", `${base(owner)}/signins/${enc(id)}/finish`, { sealed })),
    signinCancel: async (owner, id) => {
      await call("DELETE", `${base(owner)}/signins/${enc(id)}`);
    },
    pauseAccount: async (owner, account, paused) => decode(gatewayAccountD, await call("PATCH", `${base(owner)}/accounts/${enc(account)}`, { paused })),
    removeAccount: async (owner, account) => {
      await call("DELETE", `${base(owner)}/accounts/${enc(account)}`);
    },
  };
}
