/** The zone a time is written in: Postgres says `+00`, Scylla `+0000`, JSON mostly `Z`. */
const WRITTEN = /:\d\d(?:\.\d+)?(?:Z|([+-])(\d\d):?(\d\d)?)$/;

function zoneIn(value: string) {
  const at = WRITTEN.exec(value);
  if (!at) return "";
  const [, sign, hours = "0", minutes = "00"] = at;
  const past = minutes === "00" ? "" : ":" + minutes;
  return Number(hours) || past ? `UTC${sign}${Number(hours)}${past}` : "UTC";
}

/** The zone a column's times are written in, as "UTC" or "UTC+2": they're shown as they're stored, not in the reader's own. Nothing where they have none or differ. */
export function zoneOf(values: readonly (string | null)[]): string {
  const [zone = "", ...others] = new Set(values.flatMap((v) => (v ? [zoneIn(v)] : [])));
  return others.length ? "" : zone;
}
