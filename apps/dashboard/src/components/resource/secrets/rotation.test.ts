import { expect, test } from "vitest";
import { planned, readWindow, windowWrong, writeWindow } from "./rotation";

test("another plan keeps the rest of the link, and hours never go without a schedule", () => {
  const link = { kind: "saas", ref: "srt_1", field: "secret", mode: "managed" as const, options: { role: "app", rotate_days: 30, rotate_window: "sun 02:00-04:00" } };
  expect(planned(link, { days: 90, window: null, grace: 60 }).options).toEqual({ role: "app", rotate_days: 90, grace_minutes: 60 });
  expect(planned(link, { days: null, window: readWindow("daily 03:00-05:00"), grace: 60 }).options).toEqual({ role: "app", grace_minutes: 60 });
});

test("hours are written the way the server reads them", () => {
  for (const said of ["sun 02:00-04:00", "mon,thu 22:00-01:00", "daily 03:00-05:00"]) expect(writeWindow(readWindow(said)!)).toBe(said);
  expect(windowWrong({ days: [0], from: "23:30", to: "00:10" })).toBeTruthy();
  expect(windowWrong({ days: [0], from: "22:00", to: "01:00" })).toBeUndefined();
});
