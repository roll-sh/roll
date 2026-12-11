/**
 * The model gateway's plan on the relay (docs/code/gateway.md): what `agents-api` builds into every
 * page's agents client. The gateway's settings, checks and usage (`agents-gateway.ts`) load only with
 * the screens that show them.
 */

import { gatewayKeyMadeD, gatewayMovedD, gatewayPlanD, type GatewayJoin, type GatewayKeyMade, type GatewayKeyNew, type GatewayMoved, type GatewayPlan, type MachineId } from "./agents-api";
import type { Call } from "./automations-api";
import { decode } from "./decode";

const enc = encodeURIComponent;

/** The owner's gateway plan (owner only: agent tokens get a 403). `get` answers `null` before one is set. */
export interface GatewayApi {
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
}

/** `GatewayApi` over the relay. */
export function createGatewayApi(call: Call): GatewayApi {
  const base = (owner: string) => `/v1/code/agents/${enc(owner)}/gateway`;
  return {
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
  };
}
