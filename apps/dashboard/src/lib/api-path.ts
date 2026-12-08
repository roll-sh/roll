/**
 * A path for roll's API, refused when a segment is `.` or `..` (or `%2e`/`%2E` in any mix, which the
 * URL parser treats the same). Ids come from addresses people are sent (`?of=`, `?preview=`), and
 * `encodeURIComponent` leaves dots alone: `/v1/previews/${id}/sessions` with `..` would resolve to
 * another route, called with the viewer's session.
 */
export function apiPath(path: string): string {
  const pathname = path.split(/[?#]/, 1)[0];
  if (pathname.split("/").some((s) => /^(?:\.|%2e){1,2}$/i.test(s))) throw new Error(`Not a path roll's API takes: ${pathname.slice(0, 120)}`);
  return path;
}
