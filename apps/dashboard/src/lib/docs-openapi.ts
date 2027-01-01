import { MCP_URL } from "./marketing";
import { SITE } from "./site-family";

/**
 * What a tool reads before it calls roll's API: `/docs/apps-openapi.json`, the apps API as
 * docs/apps/openapi.json has it (apps-control's tests write that), with roll.sh's address and without
 * what apps there can't do; and `/.well-known/api-catalog` (RFC 9727), which says where that and the
 * docs are. The server makes both when they're asked for (lib/site-text.ts).
 */
export const OPENAPI_PATH = "/docs/apps-openapi.json";
export const CATALOG_PATH = "/.well-known/api-catalog";
const API = new URL(MCP_URL).origin;

const FILE = import.meta.glob<string>("../../../../docs/apps/openapi.json", { query: "?raw", import: "default", eager: true });
/** A shell, a disk or a network of its own: apps on roll.sh have none. */
const NOT_HERE = /\/(ssh|shell|exec|files|tunnel|volume|private-network|preview-domain|sandboxes|template|data)(\/|$)/;

interface OpenApi {
  info: { title: string; description: string; version: string };
  servers: { url: string; description: string }[];
  paths: Record<string, unknown>;
}

let made: string | undefined;
function document(): string | undefined {
  const source = Object.values(FILE)[0];
  if (!source) return;
  const api = JSON.parse(source) as OpenApi;
  return JSON.stringify({
    ...api,
    info: { ...api.info, description: `Deploy and run apps on roll. How to sign in, and what an error looks like: ${SITE}/docs/reference/http-api. The names of the shapes (Service, Environment, Deployment) are explained in https://github.com/roll-sh/roll/blob/main/docs/apps/http-api.md.` },
    servers: [{ url: API, description: "roll.sh" }],
    paths: Object.fromEntries(Object.entries(api.paths).filter(([path]) => !NOT_HERE.test(path))),
  });
}

const json = (body: string, type: string, more: Record<string, string> = {}) => new Response(body, { headers: { "content-type": type, "access-control-allow-origin": "*", ...more } });

export function openApi(): Response | undefined {
  const text = (made ??= document());
  return text ? json(text, "application/vnd.oai.openapi+json;version=3.1") : undefined;
}

export const apiCatalog = () =>
  json(
    `${JSON.stringify(
      {
        linkset: [
          {
            anchor: `${API}/v1/apps`,
            "service-desc": [{ href: SITE + OPENAPI_PATH, type: "application/vnd.oai.openapi+json" }],
            "service-doc": [{ href: `${SITE}/docs/reference/http-api`, type: "text/html" }, { href: `${SITE}/docs/reference/http-api.md`, type: "text/markdown" }],
          },
          {
            anchor: `${API}/v1/mcp`,
            "service-desc": [{ href: `${API}/v1/mcp/server-card`, type: "application/mcp-server-card+json" }],
            "service-doc": [{ href: `${SITE}/docs/access/connect`, type: "text/html" }, { href: `${SITE}/docs/access/connect.md`, type: "text/markdown" }],
          },
        ],
      },
      null,
      2,
    )}\n`,
    'application/linkset+json; profile="https://www.rfc-editor.org/info/rfc9727"',
    { link: `<${SITE}${CATALOG_PATH}>; rel="api-catalog"` },
  );
