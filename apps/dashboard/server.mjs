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
// it loads, writes `ROLL_READY_FILE` and takes no connection until SIGHUP (SIGUSR1 would start
// Node's inspector); then it listens and writes `ROLL_SERVING_FILE`. On SIGUSR2 (the next build
// serves) it stops accepting, finishes what it has and exits.
import { writeFileSync } from "node:fs";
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
const TYPES = { ".sh": "application/x-sh" };

const inherited = process.env.ROLL_LISTEN_FDS?.split(",")[0]?.split("=").pop();
const listen = inherited
  ? { node: { fd: Number(inherited) } }
  : { hostname: values.hostname ?? process.env.HOST, port: Number(values.port ?? process.env.PORT ?? 3000) };

const held = process.env.ROLL_SWAP_HOLD === "1";
const server = serve({
  ...listen,
  manual: true,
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
// Held, it has taken nothing: SIGUSR2 then just ends it.
process.on("SIGUSR2", () => {
  // A request still running after this long is cut: the supervisor's own stop waits less.
  setTimeout(() => process.exit(0), 20_000).unref();
  server.close().catch(() => {}).finally(() => process.exit(0));
});
const say = (variable, what) => process.env[variable] && writeFileSync(process.env[variable], what);
const go = held ? new Promise((resolve) => process.once("SIGHUP", resolve)) : Promise.resolve();
if (held) say("ROLL_READY_FILE", "ready\n");
await go;
await server.serve();
await server.ready();
say("ROLL_READY_FILE", "ready\n");
say("ROLL_SERVING_FILE", "serving\n");
