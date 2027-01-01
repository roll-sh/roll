/**
 * The sizes a server offers, as a person picks them: a power (Standard, Large, X-large) and whether
 * the sandbox is dedicated (its own virtual machine, the `vm` tier) or not. The words "shared" and
 * "VM" stay off the page. The person's question is only "does it need a machine of its own?".
 */

import type { SandboxPrice, SandboxTier } from "./agents-api";
import type { SandboxOffer } from "./sandboxes-api";

/** One size as a choice: what it's called on the page. */
export interface SizeChoice {
  size: SandboxOffer;
  label: string;
}

/** Hours in an average month (365 × 24 ÷ 12): what "running all month" means. */
export const HOURS_A_MONTH = 730;

/** Hours in a month of 40-hour weeks. */
export const WORK_HOURS_A_MONTH = Math.round((HOURS_A_MONTH * 40) / 168);

/** roll's machines' list prices for an hour, in dollars (crates/roll-billing/src/machines.rs): `vm` is a machine of its own. */
export const MACHINE_RATES = {
  shared: { vcpu: 0.0007, memoryGb: 0.0011, diskGb: 0.0001 },
  vm: { vcpu: 0.0017, memoryGb: 0.003, diskGb: 0.0001 },
};

/** What an hour of a size costs at those: asleep, the disk alone, some of it free on every plan. */
export function demoSandboxPrice(tier: SandboxTier, cpu: number, memory_gb: number, disk_gb: number): SandboxPrice {
  const hour = (usd: number) => ({ price_usd: Math.round(usd * 1e6) / 1e6 });
  const { vcpu, memoryGb, diskGb } = MACHINE_RATES[tier === "vm" ? "vm" : "shared"];
  return { running: hour(cpu * vcpu + memory_gb * memoryGb + disk_gb * diskGb), stopped: hour(disk_gb * diskGb) };
}

const sameShape = (a: SandboxOffer, b: SandboxOffer) => a.cpu === b.cpu && a.memory_gb === b.memory_gb;

/** A size's name as a word: `standard` → Standard, `xlarge` → X-large, `vm-large` → Large. */
function word(name: string): string {
  const bare = name.replace(/^vm(-|$)/, "") || "standard";
  const x = /^x(?=[a-z]{4,})/.test(bare) ? `x-${bare.slice(1)}` : bare;
  return x.charAt(0).toUpperCase() + x.slice(1);
}

/**
 * The server's sizes split into the two modes, each in the server's order (its first is the
 * default). A dedicated size is called what the plain size of its shape is called, so Large means
 * the same power in both.
 */
export function sizeChoices(sizes: readonly SandboxOffer[]): { plain: SizeChoice[]; dedicated: SizeChoice[] } {
  const plain = sizes.filter((s) => s.tier !== "vm").map((size) => ({ size, label: word(size.name) }));
  const dedicated = sizes
    .filter((s) => s.tier === "vm")
    .map((size) => ({ size, label: plain.find((p) => sameShape(p.size, size))?.label ?? word(size.name) }));
  return { plain, dedicated };
}

/**
 * The size to switch to when the person turns dedicated on or off: the same label, else the same
 * shape, else the nearest in power (CPUs, then memory), else the mode's first.
 */
export function counterpart(sizes: readonly SandboxOffer[], from: SandboxOffer, dedicated: boolean): SandboxOffer | null {
  const all = sizeChoices(sizes);
  const mode = dedicated ? all.dedicated : all.plain;
  if (!mode.length) return null;
  const label = [...all.plain, ...all.dedicated].find((c) => c.size.name === from.name)?.label;
  const named = mode.find((c) => c.label === label) ?? mode.find((c) => sameShape(c.size, from));
  if (named) return named.size;
  const distance = (s: SandboxOffer) => Math.abs(s.cpu - from.cpu) * 1000 + Math.abs(s.memory_gb - from.memory_gb);
  return [...mode].sort((a, b) => distance(a.size) - distance(b.size))[0].size;
}

/** What a size is called on the page. */
export function sizeLabel(sizes: readonly SandboxOffer[], size: SandboxOffer): string {
  const all = sizeChoices(sizes);
  return [...all.plain, ...all.dedicated].find((c) => c.size.name === size.name)?.label ?? word(size.name);
}

/** What running all month would be charged, in dollars to the cent (`$5.00`), at least `$0.01`. */
export function formatMonthly(hourlyUsd: number): string {
  const month = hourlyUsd * HOURS_A_MONTH;
  return month < 0.01 ? "<$0.01" : `$${month.toFixed(2)}`;
}

/**
 * The sizes as cards, one a power: each with its plain and its dedicated size (either may be
 * missing), in the server's order. The cards stay put when the person turns dedicated on: a power
 * with no dedicated size is shown, and can't be picked then.
 */
export interface SizeRow {
  label: string;
  plain: SandboxOffer | null;
  dedicated: SandboxOffer | null;
}

export function sizeRows(sizes: readonly SandboxOffer[]): SizeRow[] {
  const { plain, dedicated } = sizeChoices(sizes);
  const rows: SizeRow[] = plain.map((p) => ({ label: p.label, plain: p.size, dedicated: null }));
  for (const d of dedicated) {
    const row = rows.find((r) => r.label === d.label && !r.dedicated);
    if (row) row.dedicated = d.size;
    else rows.push({ label: d.label, plain: null, dedicated: d.size });
  }
  return rows;
}
