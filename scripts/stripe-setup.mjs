#!/usr/bin/env node
// Makes what roll's billing needs in a Stripe account (docs/billing.md, "Turning it on"): the
// plans and their monthly prices, the billing portal's configuration and the webhook endpoint.
//
//   STRIPE_KEY_FILE=<0600 file> node scripts/stripe-setup.mjs --api https://api.roll.sh \
//     --web https://roll.sh --webhook-secret-to <new file>
//
// Without --api it makes no webhook: in development `stripe listen --forward-to` is one.
// Run again, it finds what it made by its metadata and changes only what differs. The key is read
// from a file and never printed; the webhook's signing secret, which Stripe shows once, is written
// to a new file of its own (0600) and never printed either.

import { readFileSync, writeFileSync } from "node:fs";

const VERSION = "2026-12-16.endive"; // crates/roll-billing/src/stripe.rs, API_VERSION
const PLANS = [
  { id: "pro", name: "roll Pro", cents: 2000, about: "Comes with $20 of usage each month." },
  { id: "team", name: "roll Team", cents: 10000, about: "Comes with $100 of usage each month." },
  { id: "scale", name: "roll Scale", cents: 50000, about: "Comes with $500 of usage each month." },
];
/** Stripe's "Infrastructure as a service (IaaS) - business use": what its tax monitoring goes by. */
const TAX_CODE = "txcd_10101000";
const METHODS = ["card", "apple_pay", "google_pay", "link", "amazon_pay", "paypal"];
/** Its payments arrive days later, and can bounce: usage would run unpaid meanwhile. */
const TOO_LATE = ["us_bank_account"];
const EVENTS = [
  "customer.subscription.created",
  "customer.subscription.updated",
  "customer.subscription.deleted",
  "invoice.paid",
  "invoice.payment_failed",
  "invoice.voided",
  "charge.dispute.created",
  "charge.dispute.closed",
];

const arg = (name) => {
  const i = process.argv.indexOf(`--${name}`);
  return i < 0 ? undefined : process.argv[i + 1];
};
const stop = (why) => {
  console.error(why);
  process.exit(1);
};
const api = arg("api")?.replace(/\/$/, "");
const web = arg("web")?.replace(/\/$/, "");
const secretTo = arg("webhook-secret-to");
if (!web?.startsWith("https://") || (api && !api.startsWith("https://"))) stop("give --web, and --api for the webhook, both https://");
if (!process.env.STRIPE_KEY_FILE) stop("STRIPE_KEY_FILE names a file with the Stripe key");
const key = readFileSync(process.env.STRIPE_KEY_FILE, "utf8").trim();
if (!/^(sk|rk)_(test|live)_/.test(key)) stop("that file holds no Stripe secret key");

/** `{a: {b: [1]}}` as Stripe's `a[b][0]=1`. */
const form = (v, at = "", out = new URLSearchParams()) => {
  if (v !== null && typeof v === "object") for (const [k, x] of Object.entries(v)) form(x, at ? `${at}[${k}]` : k, out);
  else if (v !== undefined) out.append(at, String(v));
  return out;
};
async function stripe(method, path, body) {
  const query = method === "GET" && body ? `?${form(body)}` : "";
  const res = await fetch(`https://api.stripe.com/v1/${path}${query}`, {
    method,
    headers: { authorization: `Bearer ${key}`, "stripe-version": VERSION },
    body: method === "GET" ? undefined : form(body ?? {}),
  });
  const v = await res.json();
  if (!res.ok) stop(`Stripe refused ${method} ${path}: ${v.error?.message ?? res.status}`);
  return v;
}
async function all(path, query = {}) {
  const out = [];
  for (let after; ; ) {
    const page = await stripe("GET", path, { ...query, limit: 100, starting_after: after });
    out.push(...page.data);
    if (!page.has_more) return out;
    after = page.data.at(-1).id;
  }
}

const products = await all("products", { active: true });
const prices = {};
const portalProducts = [];
for (const p of PLANS) {
  const details = { name: p.name, description: p.about, tax_code: TAX_CODE, metadata: { roll_plan: p.id } };
  const had = products.find((x) => x.metadata.roll_plan === p.id);
  const product = had ? await stripe("POST", `products/${had.id}`, details) : await stripe("POST", "products", details);
  // A price never changes at Stripe: another amount is another price.
  const price =
    (await all("prices", { product: product.id, active: true })).find((x) => x.unit_amount === p.cents && x.currency === "usd" && x.recurring?.interval === "month" && x.recurring.interval_count === 1) ??
    (await stripe("POST", "prices", { product: product.id, currency: "usd", unit_amount: p.cents, recurring: { interval: "month" }, tax_behavior: "exclusive", metadata: { roll_plan: p.id } }));
  prices[p.id] = price.id;
  portalProducts.push({ product: product.id, prices: [price.id] });
}

// Every way to pay that works for a monthly plan in dollars and says at once whether it was paid. PayPal also has to be connected once in
// the Stripe account. Consumer credit isn't turned on: paid plans are for businesses.
const methods = (await all("payment_method_configurations")).find((c) => c.is_default && !c.parent);
if (!methods) stop("the account has no default payment methods");
const turned = await stripe("POST", `payment_method_configurations/${methods.id}`, Object.fromEntries([...METHODS.map((m) => [m, "on"]), ...TOO_LATE.map((m) => [m, "off"])].map(([m, preference]) => [m, { display_preference: { preference } }])));
console.log(`pay with   ${METHODS.filter((m) => turned[m]?.available).join(", ")}`);
const waiting = METHODS.filter((m) => !turned[m]?.available);
if (waiting.length) console.log(`waiting    ${waiting.join(", ")} (Stripe hasn't made these available to the account)`);

const portal = {
  business_profile: { headline: "Your roll plan, payment details and invoices", privacy_policy_url: `${web}/legal/privacy`, terms_of_service_url: `${web}/legal/terms` },
  default_return_url: `${web}/dashboard/settings/billing`,
  metadata: { roll: "billing" },
  features: {
    customer_update: { enabled: true, allowed_updates: ["name", "email", "address", "tax_id"] },
    invoice_history: { enabled: true },
    payment_method_update: { enabled: true },
    // The terms: a cancelled plan runs to the end of what was paid for.
    subscription_cancel: { enabled: true, mode: "at_period_end" },
    subscription_update: {
      enabled: true,
      default_allowed_updates: ["price"],
      products: portalProducts,
      // A bigger plan is paid for now; a smaller one starts when the paid month is over.
      proration_behavior: "always_invoice",
      schedule_at_period_end: { conditions: [{ type: "decreasing_item_amount" }] },
    },
  },
};
const hadPortal = (await all("billing_portal/configurations", { active: true })).find((c) => c.metadata?.roll === "billing");
const configuration = await stripe("POST", hadPortal ? `billing_portal/configurations/${hadPortal.id}` : "billing_portal/configurations", portal);

if (api) {
  const hookUrl = `${api}/v1/billing/stripe/webhook`;
  const hadHook = (await all("webhook_endpoints")).find((h) => h.url === hookUrl);
  if (hadHook) {
    await stripe("POST", `webhook_endpoints/${hadHook.id}`, { enabled_events: EVENTS });
    console.log(`webhook    ${hadHook.id} (was there: Stripe doesn't show its signing secret again)`);
  } else {
    if (!secretTo) stop("give --webhook-secret-to: a new file for the webhook's signing secret, which Stripe shows once");
    writeFileSync(secretTo, "", { mode: 0o600, flag: "wx" });
    const hook = await stripe("POST", "webhook_endpoints", { url: hookUrl, enabled_events: EVENTS, api_version: VERSION, description: "roll's plans and payments" });
    writeFileSync(secretTo, hook.secret);
    console.log(`webhook    ${hook.id} (its signing secret is in ${secretTo})`);
  }
}

console.log(`StripePricePro=${prices.pro}`);
console.log(`StripePriceTeam=${prices.team}`);
console.log(`StripePriceScale=${prices.scale}`);
console.log(`StripePortal=${configuration.id}`);
console.log(key.includes("_live_") ? "live: this is real money" : "test: no real money");
