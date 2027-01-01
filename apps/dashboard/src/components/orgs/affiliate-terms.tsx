import { Clock } from "lucide-react";
import type { AffiliateTerms } from "@/lib/orgs-api";
import { AnimatedHeight } from "../agents/animated-height";
import { Switch } from "../ui";

/** A new org made from another: one company's project under a name of its own. It isn't said publicly until they say so. */
export const NEW_ORG: AffiliateTerms = { public: false, pays: true, access: "everyone" };
/** Two that exist: it's said publicly, and each pays and decides for itself. */
export const LINKED: AffiliateTerms = { public: true, pays: false, access: "none" };

/** What a link does, in a few words, for a row: "Acme pays · everyone in Acme has access · shown publicly". */
export function termsSaid(t: AffiliateTerms, parent: string): string {
  return [
    t.pays ? `${parent} pays` : "pays for itself",
    t.access === "everyone" ? `everyone in ${parent} has access` : t.access === "admins" ? `${parent}'s owners and admins have access` : null,
    t.public ? "shown publicly" : "not shown publicly",
  ]
    .filter(Boolean)
    .join(" · ");
}

/** The same as what saying yes to it does, a sentence each. */
export function termsDo(t: AffiliateTerms, parent: string, child: string): string[] {
  return [
    t.public && "Both pages say so publicly.",
    t.pays && `${parent} pays for what ${child} uses, and ${child} is on ${parent}'s plan.`,
    t.access === "admins" && `${parent}'s owners and admins have the same role in ${child}.`,
    t.access === "everyone" && `Everyone in ${parent} is in ${child} too, with the role they have in ${parent}.`,
  ].filter((s) => s !== false);
}

/**
 * The three things a link between two orgs does (docs/orgs.md, "Affiliated organisations"), each a
 * switch. `waits`: what was asked of the other org's owners and isn't answered yet.
 */
export function AffiliateTermsForm({
  parent,
  child,
  value: t,
  waits,
  waitsFor,
  disabled = false,
  onChange,
}: {
  parent: string;
  child: string;
  value: AffiliateTerms;
  waits?: AffiliateTerms | null;
  /** Whose yes it waits for. */
  waitsFor?: string;
  disabled?: boolean;
  onChange: (change: Partial<AffiliateTerms>) => void;
}) {
  const row = (label: string, says: string, on: boolean, waiting: boolean, set: (on: boolean) => void, under = false) => (
    <label className={`flex items-start justify-between gap-6 py-2.5 ${under ? "pl-4" : ""} ${disabled ? "" : "cursor-pointer"}`}>
      <span className="min-w-0">
        <span className="block text-[13px]">{label}</span>
        <span className="mt-0.5 block text-[12.5px] leading-relaxed text-pretty text-muted">{says}</span>
        {waiting && (
          <span className="mt-1 flex items-center gap-1.5 text-[12.5px] text-accent">
            <Clock aria-hidden className="size-3.5" strokeWidth={1.5} /> Waiting for an owner of {waitsFor} to say yes
          </span>
        )}
      </span>
      <Switch aria-label={label} checked={on} disabled={disabled || waiting} onChange={set} />
    </label>
  );
  const access = t.access !== "none";
  return (
    <div className="divide-y divide-line">
      {row("Show it publicly", "Both pages say they're affiliated. While it's off, only their own people see it.", t.public, !t.public && !!waits?.public, (on) => onChange({ public: on }))}
      {row(`${parent} pays`, `${child} is on ${parent}'s plan, and what it uses is on ${parent}'s bill, listed on its own.`, t.pays, !t.pays && !!waits?.pays, (on) => onChange({ pays: on }))}
      <div>
        {row(`${parent}'s people have access`, `Its owners and admins have the same role in ${child}, for as long as they're in ${parent}.`, access, !access && !!waits && waits.access !== "none", (on) => onChange({ access: on ? "everyone" : "none" }))}
        <AnimatedHeight>
          {access && row("Members too", `Everyone in ${parent} is in ${child}. While it's off, members are invited to ${child} one by one.`, t.access === "everyone", t.access === "admins" && waits?.access === "everyone", (on) => onChange({ access: on ? "everyone" : "admins" }), true)}
        </AnimatedHeight>
      </div>
    </div>
  );
}
