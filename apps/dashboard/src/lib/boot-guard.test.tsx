import { afterEach, expect, it, vi } from "vitest";
import { bootGuard, markBooted } from "./boot-guard";
import { RELOAD_KEY } from "./stale-build";

afterEach(() => {
  vi.useRealTimers();
  document.head.innerHTML = "";
  document.body.innerHTML = "";
  sessionStorage.clear();
});

const entry = () => [...document.querySelectorAll<HTMLScriptElement>("script[type=module]")].filter((s) => s.src.endsWith("/assets/index-N1.js"));

it("asks once more for the page's entry when it doesn't arrive, then reloads once a minute, then says so instead of leaving skeletons", () => {
  vi.useFakeTimers();
  const beacon = vi.fn((_url: string, _body: string) => true);
  Object.defineProperty(navigator, "sendBeacon", { value: beacon, configurable: true });
  const reload = vi.fn();
  const script = document.createElement("script");
  script.type = "module";
  script.src = "/assets/index-N1.js";
  document.body.append(script);
  bootGuard(RELOAD_KEY, 60_000, 1500, "/dashboard/client-errors", reload);

  // A 404 from a node of the older build: asked again after a moment, not at once.
  script.dispatchEvent(new Event("error"));
  expect(entry()).toHaveLength(1);
  vi.advanceTimersByTime(1500);
  expect(entry()).toHaveLength(2);

  // Failing again: the page reloads, under stale-build's guard.
  entry()[1].dispatchEvent(new Event("error"));
  expect(reload).toHaveBeenCalledTimes(1);
  expect(Number(sessionStorage.getItem(RELOAD_KEY))).toBeGreaterThan(0);

  // Within the minute it doesn't reload again: one report and a notice with Reload.
  entry()[1].dispatchEvent(new Event("error"));
  expect(reload).toHaveBeenCalledTimes(1);
  expect(beacon).toHaveBeenCalledTimes(1);
  expect(JSON.parse(beacon.mock.calls[0][1])).toMatchObject({ kind: "route", stale: true, message: "The page's code didn't load: /assets/index-N1.js" });
  const notice = document.querySelector("[role=alert]")!;
  expect(notice.textContent).toContain("This page didn't load.");
  notice.querySelector("button")!.click();
  expect(reload).toHaveBeenCalledTimes(2);

  // Once the app runs, a chunk that fails is Vite's to report.
  markBooted();
  const late = document.createElement("script");
  late.type = "module";
  late.src = "/assets/later-L1.js";
  document.body.append(late);
  late.dispatchEvent(new Event("error"));
  vi.advanceTimersByTime(1500);
  expect(document.querySelectorAll("script[src$='later-L1.js']")).toHaveLength(1);
});
