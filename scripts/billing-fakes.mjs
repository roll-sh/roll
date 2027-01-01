#!/usr/bin/env node
// Local stand-ins for Stripe and roll's machines service, so billing runs end to end on one
// computer with no keys and no outside call (docs/billing.md, "Local development").
//
//   node scripts/billing-fakes.mjs
//
// Stripe (ROLL_STRIPE_API_URL=http://127.0.0.1:12111) answers what roll-billing calls: customers,
// Checkout sessions, portal sessions and invoices for usage. Its Checkout and portal are pages here:
// paying, switching plan, cancelling or failing a payment sends rolld the signed webhook Stripe
// would (ROLL_STRIPE_WEBHOOK_SECRET), then goes back to roll.
//
// Machines (ROLL_MACHINES_URL=http://127.0.0.1:12112) keeps the quotas, suspensions and resumes
// billing pushes, and serves a usage feed (`GET /v1/usage`) that `POST /fake/usage` fills.
// `GET /fake/state` on either port shows what each holds. Nothing is kept on disk.
//
// Environment: ROLL_URL (rolld, default http://127.0.0.1:7070), FAKE_STRIPE_PORT (12111),
// FAKE_MACHINES_PORT (12112), ROLL_STRIPE_WEBHOOK_SECRET (whsec_local), ROLL_MACHINES_API_KEY
// (mk_local), and the price ids ROLL_STRIPE_PRICE_{PRO,TEAM,SCALE} (price_pro, price_team,
// price_scale). Use the same values for rolld.

import { createHmac } from "node:crypto";
import { createServer } from "node:http";

const env = (k, d) => process.env[k]?.trim() || d;
const ROLL = env("ROLL_URL", "http://127.0.0.1:7070").replace(/\/$/, "");
const STRIPE_PORT = Number(env("FAKE_STRIPE_PORT", "12111"));
const MACHINES_PORT = Number(env("FAKE_MACHINES_PORT", "12112"));
const WEBHOOK_SECRET = env("ROLL_STRIPE_WEBHOOK_SECRET", "whsec_local");
const MACHINES_KEY = env("ROLL_MACHINES_API_KEY", "mk_local");
const STRIPE_URL = `http://127.0.0.1:${STRIPE_PORT}`;
const PRICES = {
  [env("ROLL_STRIPE_PRICE_PRO", "price_pro")]: { plan: "Pro", cents: 2000 },
  [env("ROLL_STRIPE_PRICE_TEAM", "price_team")]: { plan: "Team", cents: 10000 },
  [env("ROLL_STRIPE_PRICE_SCALE", "price_scale")]: { plan: "Scale", cents: 50000 },
};

// ---------------------------------------------------------------- shared

const MAX_BODY = 1 << 20;
const read = (req) =>
  new Promise((ok, fail) => {
    let size = 0;
    const parts = [];
    req.on("data", (c) => {
      size += c.length;
      if (size > MAX_BODY) {
        fail(new Error("body too large"));
        req.destroy();
      } else parts.push(c);
    });
    req.on("end", () => ok(Buffer.concat(parts).toString("utf8")));
    req.on("error", fail);
  });
const json = (res, status, body) => {
  res.writeHead(status, { "content-type": "application/json" });
  res.end(JSON.stringify(body));
};
const html = (res, body) => {
  res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
  res.end(body);
};
const see = (res, to) => {
  res.writeHead(303, { location: to });
  res.end();
};
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
const log = (...a) => console.log(new Date().toISOString().slice(11, 19), ...a);

// ---------------------------------------------------------------- Stripe

const stripe = { n: 0, customers: new Map(), sessions: new Map(), portals: new Map(), subscriptions: new Map(), invoices: new Map(), events: [] };
const id = (prefix) => `${prefix}_local${String(++stripe.n).padStart(4, "0")}`;

/** Stripe's form encoding, flattened: `metadata[roll_account]` stays a key. */
const form = (body) => Object.fromEntries(new URLSearchParams(body));

/** Sends rolld the event Stripe would, signed as Stripe signs (`t=…,v1=…`). */
async function webhook(type, object) {
  const event = { id: id("evt"), object: "event", type, created: Math.floor(Date.now() / 1000), data: { object } };
  const body = JSON.stringify(event);
  const t = Math.floor(Date.now() / 1000);
  const v1 = createHmac("sha256", WEBHOOK_SECRET).update(`${t}.${body}`).digest("hex");
  stripe.events.push({ id: event.id, type, at: new Date().toISOString() });
  try {
    const r = await fetch(`${ROLL}/v1/billing/stripe/webhook`, {
      method: "POST",
      headers: { "content-type": "application/json", "stripe-signature": `t=${t},v1=${v1}` },
      body,
    });
    log(`stripe: ${type} → rolld ${r.status}`);
    return r.ok;
  } catch (e) {
    log(`stripe: ${type} → rolld unreachable (${e.message})`);
    return false;
  }
}

const subscriptionObject = (s) => ({
  id: s.id,
  object: "subscription",
  customer: s.customer,
  status: s.status,
  items: { data: [{ price: { id: s.price } }] },
  metadata: { roll_account: s.account },
});
/** A plan's invoice: what `cents` buy of this month. The one that failed last is the one paid next. */
const invoice = (s, paid, cents = PRICES[s.price]?.cents ?? 0, billing_reason = "subscription_cycle") => {
  const inv = {
    id: s.unpaid ?? id("in"),
    object: "invoice",
    customer: s.customer,
    billing_reason,
    created: Math.floor(Date.now() / 1000),
    amount_paid: paid ? cents : 0,
    amount_due: cents,
    total: cents,
    total_excluding_tax: cents,
    lines: { data: [{ amount: cents, pricing: { price_details: { price: s.price } } }] },
    metadata: { roll_account: s.account },
  };
  s.unpaid = paid ? null : inv.id;
  return inv;
};
/** What's left of this month, of a price: Stripe charges that first. */
const prorated = (cents) => {
  const now = new Date();
  const [began, ends] = [0, 1].map((n) => Date.UTC(now.getUTCFullYear(), now.getUTCMonth() + n, 1));
  return Math.round((cents * (ends - now.getTime())) / (ends - began));
};
const subscriptionOf = (customer) => [...stripe.subscriptions.values()].find((s) => s.customer === customer && s.status !== "canceled");

const PAGE = (title, body) => `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>${esc(title)} · local Stripe</title>
<style>
:root{color-scheme:dark;--bg:#000;--fg:#ededed;--muted:#a1a1a1;--line:#262626;--accent:#4c8dff;--danger:#ff6369}
@media (prefers-color-scheme:light){:root{color-scheme:light;--bg:#fff;--fg:#111;--muted:#666;--line:#e5e5e5;--accent:#2065df;--danger:#c4282f}}
body{margin:0;background:var(--bg);color:var(--fg);font:14px/1.5 ui-sans-serif,system-ui,sans-serif}
main{max-width:420px;margin:12vh auto;padding:0 16px}
h1{font-size:20px;font-weight:600;letter-spacing:-.04em;margin:0 0 4px}
p{color:var(--muted);margin:0 0 16px}
.card{border:1px solid var(--line);border-radius:10px;padding:16px;margin:0 0 12px}
.row{display:flex;justify-content:space-between;gap:12px;font-family:ui-monospace,monospace;font-size:13px}
button,a.btn{display:inline-flex;align-items:center;height:32px;padding:0 12px;border-radius:8px;border:1px solid var(--line);background:transparent;color:var(--fg);font:inherit;font-size:13px;cursor:pointer;text-decoration:none}
button.primary{background:var(--fg);color:var(--bg);border-color:var(--fg)}
button.danger{color:var(--danger)}
form{display:inline}
.actions{display:flex;flex-wrap:wrap;gap:8px}
small{color:var(--muted);font-size:12px}
</style></head><body><main>${body}<p style="margin-top:24px"><small>A local stand-in for Stripe (scripts/billing-fakes.mjs). No card is charged.</small></p></main></body></html>`;

function checkoutPage(s) {
  const p = PRICES[s.price] ?? { plan: s.price, cents: 0 };
  return PAGE(
    "Checkout",
    `<h1>Subscribe to ${esc(p.plan)}</h1><p>For roll account <code>${esc(s.account)}</code>.</p>
<div class="card"><div class="row"><span>${esc(p.plan)}, monthly</span><span>$${(p.cents / 100).toFixed(2)}</span></div></div>
<div class="actions"><form method="post" action="/checkout/${esc(s.id)}/pay"><button class="primary">Pay $${(p.cents / 100).toFixed(2)}</button></form>
<a class="btn" href="${esc(s.cancel_url)}">Back to roll</a></div>`,
  );
}

function portalPage(p) {
  const sub = subscriptionOf(p.customer);
  const plan = sub ? (PRICES[sub.price]?.plan ?? sub.price) : "none";
  const switches = Object.entries(PRICES)
    .filter(([price]) => sub && price !== sub.price)
    .map(([price, v]) => `<form method="post" action="/portal/${esc(p.id)}/switch?price=${encodeURIComponent(price)}"><button>Switch to ${esc(v.plan)}</button></form>`)
    .join("");
  return PAGE(
    "Billing portal",
    `<h1>Billing portal</h1><p>Customer <code>${esc(p.customer)}</code>.</p>
<div class="card"><div class="row"><span>Subscription</span><span>${esc(plan)}${sub ? ` · ${esc(sub.status)}` : ""}</span></div></div>
${
  sub
    ? `<div class="actions" style="margin-bottom:12px">${switches}</div>
<div class="actions" style="margin-bottom:12px"><form method="post" action="/portal/${esc(p.id)}/fail"><button>Fail a payment</button></form>
<form method="post" action="/portal/${esc(p.id)}/pay"><button>Pay the invoice</button></form>
<form method="post" action="/portal/${esc(p.id)}/cancel"><button class="danger">Cancel the subscription</button></form></div>`
    : `<p>No subscription: choose a plan on roll's billing page.</p>`
}
<a class="btn" href="${esc(p.return_url)}">Back to roll</a>`,
  );
}

async function stripeApi(req, res, url) {
  const path = url.pathname;
  if (req.method === "GET" && path === "/fake/state")
    return json(res, 200, {
      customers: [...stripe.customers.values()],
      subscriptions: [...stripe.subscriptions.values()],
      invoices: [...stripe.invoices.values()],
      events: stripe.events,
    });

  // Stripe's API: the secret key as bearer (any `sk_test_…` here; never a real one).
  if (path.startsWith("/v1/")) {
    if (!/^Bearer sk_test_/.test(req.headers.authorization ?? "")) return json(res, 401, { error: { type: "invalid_request_error", message: "a test key (sk_test_…) is expected" } });
    const f = form(await read(req));
    if (req.method === "POST" && path === "/v1/customers") {
      const c = { id: id("cus"), object: "customer", metadata: { roll_account: f["metadata[roll_account]"] } };
      stripe.customers.set(c.id, c);
      log(`stripe: customer ${c.id} for ${c.metadata.roll_account}`);
      return json(res, 200, c);
    }
    if (req.method === "POST" && path === "/v1/checkout/sessions") {
      const price = f["line_items[0][price]"];
      if (!PRICES[price]) return json(res, 400, { error: { message: `no such price: ${price}` } });
      const s = { id: id("cs"), customer: f.customer, price, account: f["subscription_data[metadata][roll_account]"] ?? f.client_reference_id, success_url: f.success_url, cancel_url: f.cancel_url };
      stripe.sessions.set(s.id, s);
      return json(res, 200, { id: s.id, object: "checkout.session", url: `${STRIPE_URL}/checkout/${s.id}` });
    }
    if (req.method === "POST" && path === "/v1/billing_portal/sessions") {
      const p = { id: id("bps"), customer: f.customer, return_url: f.return_url };
      stripe.portals.set(p.id, p);
      return json(res, 200, { id: p.id, object: "billing_portal.session", url: `${STRIPE_URL}/portal/${p.id}` });
    }
    // Usage: an invoice, its one item, then paid at once (refused while the customer's last payment failed).
    if (req.method === "POST" && path === "/v1/invoices") {
      const key = req.headers["idempotency-key"];
      const before = [...stripe.invoices.values()].find((i) => key && i.idempotency_key === key);
      if (before) return json(res, 200, before);
      const inv = { id: id("in"), object: "invoice", customer: f.customer, status: "draft", total: 0, attempt_count: 0, metadata: { roll_account: f["metadata[roll_account]"], roll_period: f["metadata[roll_period]"] }, idempotency_key: key ?? null };
      stripe.invoices.set(inv.id, inv);
      return json(res, 200, inv);
    }
    if (req.method === "POST" && path === "/v1/invoiceitems") {
      const inv = stripe.invoices.get(f.invoice);
      if (!inv) return json(res, 400, { error: { message: `no such invoice: ${f.invoice}` } });
      inv.total = Number(f.amount);
      inv.description = f.description;
      return json(res, 200, { id: id("ii"), object: "invoiceitem", invoice: inv.id, amount: inv.total });
    }
    const one = path.match(/^\/v1\/invoices\/(\w+)(\/pay)?$/);
    if (one && stripe.invoices.has(one[1])) {
      const inv = stripe.invoices.get(one[1]);
      if (!one[2]) return json(res, 200, inv);
      inv.attempt_count += 1;
      const refused = subscriptionOf(inv.customer)?.status === "past_due";
      inv.status = refused ? "open" : "paid";
      log(`stripe: $${(inv.total / 100).toFixed(2)} of usage ${refused ? "refused" : "paid"} (${inv.metadata.roll_account}, ${inv.metadata.roll_period})`);
      return refused ? json(res, 402, { error: { type: "card_error", message: "Your card was declined." } }) : json(res, 200, inv);
    }
    return json(res, 404, { error: { message: `the local Stripe has no ${req.method} ${path}` } });
  }

  // Checkout's page and its Pay.
  let m = path.match(/^\/checkout\/([\w]+)(\/pay)?$/);
  if (m) {
    const s = stripe.sessions.get(m[1]);
    if (!s) return json(res, 404, { error: { message: "no such session" } });
    if (!m[2]) return html(res, checkoutPage(s));
    if (req.method !== "POST") return see(res, `/checkout/${s.id}`);
    const sub = { id: id("sub"), customer: s.customer, price: s.price, account: s.account, status: "active" };
    stripe.subscriptions.set(sub.id, sub);
    stripe.sessions.delete(s.id);
    await webhook("customer.subscription.created", subscriptionObject(sub));
    await webhook("invoice.paid", invoice(sub, true, prorated(PRICES[sub.price]?.cents ?? 0), "subscription_create"));
    return see(res, s.success_url);
  }

  // The portal's page and what it does.
  m = path.match(/^\/portal\/([\w]+)(?:\/(switch|cancel|fail|pay))?$/);
  if (m) {
    const p = stripe.portals.get(m[1]);
    if (!p) return json(res, 404, { error: { message: "no such portal session" } });
    if (!m[2]) return html(res, portalPage(p));
    if (req.method !== "POST") return see(res, `/portal/${p.id}`);
    const sub = subscriptionOf(p.customer);
    if (!sub) return see(res, `/portal/${p.id}`);
    if (m[2] === "switch") {
      const price = url.searchParams.get("price");
      if (PRICES[price]) {
        const more = prorated(PRICES[price].cents) - prorated(PRICES[sub.price]?.cents ?? 0);
        sub.price = price;
        sub.status = "active";
        await webhook("customer.subscription.updated", subscriptionObject(sub));
        await webhook("invoice.paid", invoice(sub, true, more, "subscription_update"));
      }
    } else if (m[2] === "cancel") {
      sub.status = "canceled";
      await webhook("customer.subscription.deleted", subscriptionObject(sub));
      return see(res, p.return_url);
    } else if (m[2] === "fail") {
      sub.status = "past_due";
      await webhook("invoice.payment_failed", invoice(sub, false));
      await webhook("customer.subscription.updated", subscriptionObject(sub));
    } else if (m[2] === "pay") {
      sub.status = "active";
      await webhook("invoice.paid", invoice(sub, true));
      await webhook("customer.subscription.updated", subscriptionObject(sub));
    }
    return see(res, `/portal/${p.id}`);
  }
  return json(res, 404, { error: { message: "not found" } });
}

// ---------------------------------------------------------------- machines

const machines = { cursor: 0, intervals: [], accounts: new Map() };
const account = (a) => {
  if (!machines.accounts.has(a)) machines.accounts.set(a, { account: a, quotas: null, suspended: null });
  return machines.accounts.get(a);
};
const INTERVAL_FIELDS = ["account", "machine", "tier", "vcpus", "memory_mb", "disk_gb", "state", "started_at", "ended_at"];

async function machinesApi(req, res, url) {
  const path = url.pathname;
  if (req.method === "GET" && path === "/fake/state")
    return json(res, 200, { cursor: machines.cursor, intervals: machines.intervals.length, accounts: [...machines.accounts.values()] });

  // Seeding: `{"intervals": [{account, machine, tier, vcpus, memory_mb, disk_gb, state, started_at, ended_at}, …]}`.
  if (req.method === "POST" && path === "/fake/usage") {
    let body;
    try {
      body = JSON.parse(await read(req));
    } catch {
      return json(res, 400, { error: { code: "bad_json", message: "a JSON body is expected" } });
    }
    const added = [];
    for (const i of body.intervals ?? []) {
      const missing = INTERVAL_FIELDS.filter((k) => i[k] == null);
      if (missing.length) return json(res, 400, { error: { code: "bad_interval", message: `missing ${missing.join(", ")}` } });
      const start = Date.parse(i.started_at);
      const end = Date.parse(i.ended_at);
      const run = i.run ?? ++machines.cursor;
      const interval = { cursor: ++machines.cursor, reserved: false, dedicated: false, run, ms: end - start, ...i };
      machines.intervals.push(interval);
      added.push(interval.cursor);
    }
    log(`machines: ${added.length} usage intervals added`);
    return json(res, 200, { added });
  }

  if (!path.startsWith("/v1/")) return json(res, 404, { error: { code: "not_found", message: "not found" } });
  if (req.headers.authorization !== `Bearer ${MACHINES_KEY}`) return json(res, 401, { error: { code: "unauthorized", message: "a key is expected" } });

  if (req.method === "GET" && path === "/v1/usage") {
    const after = Number(url.searchParams.get("after") ?? 0);
    const limit = Math.min(Number(url.searchParams.get("limit") ?? 1000), 1000);
    const intervals = machines.intervals.filter((i) => i.cursor > after).slice(0, limit);
    return json(res, 200, { intervals, next: intervals.length ? intervals[intervals.length - 1].cursor : after });
  }
  const m = path.match(/^\/v1\/accounts\/([\w-]+)\/(quotas|suspend|resume)$/);
  if (m) {
    const body = await read(req);
    const a = account(m[1]);
    if (m[2] === "quotas" && req.method === "PUT") {
      a.quotas = body ? JSON.parse(body) : {};
      log(`machines: quotas for ${m[1]}`);
    } else if (m[2] === "suspend" && req.method === "POST") {
      a.suspended = (body && JSON.parse(body).reason) || "suspended";
      log(`machines: ${m[1]} suspended (${a.suspended})`);
    } else if (m[2] === "resume" && req.method === "POST") {
      a.suspended = null;
      log(`machines: ${m[1]} resumed`);
    } else return json(res, 405, { error: { code: "method", message: "method not allowed" } });
    return json(res, 200, a);
  }
  // Sandboxes' machine API isn't faked: a sandbox on roll's machines needs the real service.
  return json(res, 501, { error: { code: "not_faked", message: `the local machines service has no ${req.method} ${path}` } });
}

// ---------------------------------------------------------------- serve

const serve = (name, port, handle) =>
  createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    handle(req, res, url).catch((e) => {
      log(`${name}: ${e.message}`);
      if (!res.headersSent) json(res, 500, { error: { message: e.message } });
    });
  }).listen(port, "127.0.0.1", () => log(`${name} on http://127.0.0.1:${port}`));

serve("stripe", STRIPE_PORT, stripeApi);
serve("machines", MACHINES_PORT, machinesApi);
