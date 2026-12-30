// `pnpm --filter dashboard start`: the production dashboard on Node. Serves the built client
// (`dist/client`; hashed assets, this build's and the last builds', then a newer build's from the
// fleet's bucket during a roll, cached for good and a miss never: `assets.mjs`) and hands every
// other request to TanStack Start's fetch handler (`dist/server/server.js`).
//
//   node server.mjs [-H <host>] [-p <port>]     (or HOST / PORT; default all interfaces, 3000)
//
// Under `rolld supervise dashboard` (deploy/cloud/README.md, "Swaps") the port is the
// supervisor's: it hands the socket over as `ROLL_LISTEN_FDS=<address>=<fd>`, so the next build's
// server shares its accept queue with this one. Started beside the one serving (`ROLL_SWAP_HOLD`),
// it loads, renders the pages most visits begin with once (`FIRST`, below), writes `ROLL_READY_FILE`
// and takes no connection until SIGHUP (SIGUSR1 would start Node's inspector); then it listens and writes `ROLL_SERVING_FILE`. On SIGUSR2 (the next build
// serves) it stops accepting, lets its connections end and exits (below).
import { writeFileSync } from "node:fs";
import net from "node:net";
import { extname } from "node:path";
import { parseArgs } from "node:util";
import { serve } from "srvx";
import { staticMiddleware } from "srvx/static";
import { fromBucket, serveAssets } from "./assets.mjs";
import app from "./dist/server/server.js";

const { values } = parseArgs({
  options: { hostname: { type: "string", short: "H" }, port: { type: "string", short: "p" } },
});

const dir = new URL("./dist/client", import.meta.url).pathname;
const assets = serveAssets(dir, fromBucket());
const files = staticMiddleware({ dir });
/** Types of files in public/ that srvx's table doesn't know (`curl roll.sh/install.sh | sh`). */
const TYPES = { ".sh": "application/x-sh", ".md": "text/markdown; charset=utf-8" };

const inherited = process.env.ROLL_LISTEN_FDS?.split(",")[0]?.split("=").pop();
const listen = inherited
  ? { node: { fd: Number(inherited) } }
  : { hostname: values.hostname ?? process.env.HOST, port: Number(values.port ?? process.env.PORT ?? 3000) };

const held = process.env.ROLL_SWAP_HOLD === "1";
const supervised = Boolean(process.env.ROLL_SERVING_FILE);
const server = serve({
  ...listen,
  manual: true,
  // srvx's own SIGTERM handler closes the server at once; the one below decides under a supervisor.
  gracefulShutdown: !supervised,
  middleware: [
    async (request, next) => {
      const { pathname } = new URL(request.url);
      const res = await (pathname.startsWith("/assets/") ? assets : files)(request, next);
      const type = TYPES[extname(pathname)];
      if (!type || res.headers.get("content-type") !== "application/octet-stream") return res;
      const headers = new Headers(res.headers);
      headers.set("content-type", type);
      return new Response(res.body, { status: res.status, statusText: res.statusText, headers });
    },
  ],
  fetch: (request) => app.fetch(request),
});

// Idle keep-alive connections outlive the edge's (roll-edge's upstream pool lets go after 30 s), so
// the edge, not this server, closes them: a request never goes out on one this end is closing.
const http = server.node?.server;
if (http) {
  http.keepAliveTimeout = 65_000;
  http.headersTimeout = 66_000;
}
// The handover (SIGUSR2: the next build serves). Held, it has taken nothing, so it just ends.
// Serving, it stops accepting but keeps every connection it has: the edge may be about to reuse an
// idle one (and a POST on one closed under it would fail), so none is closed here. A request on
// one gets its answer with `Connection: close`; the edge drops the rest after 30 s idle. It exits
// once none is left, or past the edge's idle time and a margin (a long stream is cut then).
// Node's own `close()` closes idle connections at once (closeIdleConnections), so the listener is
// closed as a plain net.Server.
let serving = false;
process.on("SIGUSR2", () => {
  if (!serving || !http) process.exit(0);
  setTimeout(() => process.exit(0), 40_000).unref();
  http.prependListener("request", (_request, response) => {
    response.shouldKeepAlive = false;
  });
  net.Server.prototype.close.call(http, () => process.exit(0));
});
// The node is stopping (its task goes: SIGTERM comes to rolld and to this server at once). rolld
// keeps taking visitors until the load balancer has let go (ROLL_EDGE_DRAIN_DELAY, 40 s), and their
// pages come from here, so this goes on serving past that; the container's StopTimeout ends it if
// that's sooner. Without a supervisor there is no edge to wait for: srvx's handler stops it.
if (supervised) {
  process.on("SIGTERM", () => (serving ? setTimeout(() => process.exit(0), 50_000) : process.exit(0)));
}
const say = (variable, what) => process.env[variable] && writeFileSync(process.env[variable], what);
// A signal handler alone doesn't keep Node's loop alive: held, a timer does (else Node ends the
// process at the unsettled await, code 13).
const go = held
  ? new Promise((resolve) => {
      const alive = setInterval(() => {}, 1 << 30);
      process.once("SIGHUP", () => resolve(clearInterval(alive)));
    })
  : Promise.resolve();
// A page's code is loaded when the first visitor asks for it, and everybody else waits meanwhile: Node
// has one thread. Held, there is nobody yet. What a page answers doesn't matter here, nor whether it
// does: nobody is signed in, and roll's API may be slow. Then its first visitor waits, as before.
const FIRST = ["/signin", "/dashboard", "/dashboard/agents"];
const FIRST_WITHIN = 20_000;
if (held) {
  const signal = AbortSignal.timeout(FIRST_WITHIN);
  const late = new Promise((resolve) => signal.addEventListener("abort", resolve, { once: true }));
  const render = async () => {
    for (const path of FIRST) {
      if (signal.aborted) return;
      const page = new Request(`http://127.0.0.1${path}`, { headers: { accept: "text/html" }, signal });
      await Promise.resolve(app.fetch(page)).then((r) => r.arrayBuffer()).catch(() => {});
    }
  };
  await Promise.race([render(), late]);
  say("ROLL_READY_FILE", "ready\n");
}
await go;
await server.serve();
await server.ready();
serving = true;
say("ROLL_READY_FILE", "ready\n");
say("ROLL_SERVING_FILE", "serving\n");
