import { expect, test } from "vitest";
import { OTHERS } from "./others";
import { ALTERNATIVES, COMPANIES } from "./pages";
import { RECORDS, ROWS, rowsOf } from "./records";
import { appMonth, awakeOn, hoursOf, visitsOf } from "./scene";

test("every company on the pages has its whole record, and every row in one is a row of its table", () => {
  expect(Object.keys(RECORDS).sort()).toEqual(COMPANIES.map((c) => c.slug).sort());
  expect(Object.keys(OTHERS).sort()).toEqual(ALTERNATIVES.map((a) => a.slug).sort());
  for (const c of COMPANIES) {
    const r = RECORDS[c.slug]!;
    expect(Object.keys(r.rows).filter((key) => !ROWS[c.need].some((row) => row.key === key)), c.slug).toEqual([]);
    expect(rowsOf(c).length, c.slug).toBeGreaterThanOrEqual(6);
    expect(r.short.split(/(?<=\.) /), c.slug).toHaveLength(2);
    expect(r.has.length * r.theirs.length * r.sources.length, c.slug).toBeGreaterThan(0);
  }
  for (const [slug, a] of Object.entries(OTHERS)) {
    expect(a.wants.filter((w) => !a.others.some((o) => o.has.includes(w.key))), slug).toEqual([]);
    for (const o of a.others) {
      if (o.mark) expect(o.source, `${slug}: ${o.name}`).toMatch(/^https:/);
      if (o.compared) expect(RECORDS, `${slug}: ${o.name}`).toHaveProperty([o.compared]);
    }
  }
});

test("the same day comes to what each one's rule makes of it", () => {
  const quiet = visitsOf(20);
  expect(hoursOf(awakeOn(quiet, { kind: "always" }))).toBe(24);
  expect(hoursOf(awakeOn([0, 5, 60], { kind: "sleeps", after: 10 })) * 60).toBe(25);
  expect(hoursOf(awakeOn(quiet, { kind: "moment" }))).toBeLessThan(hoursOf(awakeOn(quiet, { kind: "sleeps", after: 10 })));
  // $10 of an app at $0.0288 an hour is 347 hours: a third of every day fits in a month, and a whole month doesn't.
  expect(appMonth(8 * 30)).toBe("$0 a month");
  expect(appMonth(730)).toBe("$0, paused after day 14");
});
