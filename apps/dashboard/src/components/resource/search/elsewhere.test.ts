import { expect, it } from "vitest";
import type { SearchExport } from "@/lib/search-api";
import { heldSays, moved, targetOf, toOf, type Asked } from "./elsewhere";

const said = (of: Record<string, string>) => (f: string) => of[f] ?? "";
const asked = (of: Partial<Asked>, typed: Record<string, string> = {}): Asked => ({ to: "other", taken: [], parts: ["metrics", "slowlog", "audit"], encoding: "json", exact: false, key: true, site: "datadoghq.eu", headers: [], said: said(typed), ...of });
const had = { name: "default", url: "https://otlp.example.com", headers: ["authorization"], exact: false, encoding: "protobuf", streams: {} } as unknown as SearchExport;

it("makes what Grafana Cloud and Datadog each take", () => {
  expect(targetOf(asked({ to: "grafana" }, { url: "https://otlp-gateway-prod-eu-west-2.grafana.net/otlp", id: "123", token: "glc_x" }))).toEqual({ name: "grafana", body: { url: "https://otlp-gateway-prod-eu-west-2.grafana.net/otlp", exact: false, streams: ["metrics", "slowlog", "audit"], headers: { Authorization: "Basic MTIzOmdsY194" } } });
  expect(targetOf(asked({ to: "datadog", taken: ["datadog"] }, { token: "k" }))).toEqual({ name: "datadog-2", body: { url: "https://otlp.datadoghq.eu", exact: false, streams: ["metrics", "slowlog", "audit"], encoding: "protobuf", headers: { "dd-api-key": "k" } } });
});
it("leaves the key and how it's written alone in a change that names neither", () => {
  expect(targetOf(asked({ had, key: false, encoding: "protobuf", parts: ["audit"] }, { url: "https://otlp.example.com/v1/logs" }))).toEqual({ name: "default", body: { url: "https://otlp.example.com", exact: false, streams: ["audit"] } });
  expect(moved(had, "https://otlp.example.com/team")).toBe(false);
  expect(moved(had, "https://otlp.example.com:4318")).toBe(true);
});
it("says what's wrong before anything is sent", () => {
  const wrong = (of: Partial<Asked>, typed?: Record<string, string>) => (targetOf(asked(of, { url: "https://a.example.com", ...typed })) as { wrong?: string }).wrong;
  expect(wrong({}, { url: "http://a.example.com" })).toMatch(/https/);
  expect(wrong({ parts: [] })).toMatch(/at least one/);
  expect(wrong({ exact: true })).toMatch(/numbers alone/);
  expect(wrong({ headers: [{ name: "x-key", value: "" }] })).toMatch(/x-key/);
  expect(wrong({ headers: [{ name: "", value: "Bearer a" }] })).toBeUndefined();
});
it("knows the place by its host only", () => {
  expect([toOf("https://otlp.us5.datadoghq.com"), toOf("https://x.grafana.net/otlp"), toOf("https://grafana.net.example.com"), toOf("nothing")]).toEqual(["datadog", "grafana", "other", "other"]);
});
it("says why a part waits", () => {
  expect(heldSays("slowlog", { state: "error", last_error: "the collector answered 400", failures: 3, retry_at: null } as never)).toBe("Slow searches wait: the collector answered 400. 3 times in a row.");
});
