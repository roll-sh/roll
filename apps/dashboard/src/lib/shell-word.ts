/** A word as a POSIX shell reads it: as it is when it's safe, else single-quoted. Its own module, so
 *  a page that only builds a command (a change's checks) doesn't load the access client for it. */
export const shellWord = (s: string) => (/^[A-Za-z0-9_./:@%+=,-]+$/.test(s) ? s : `'${s.replace(/'/g, `'\\''`)}'`);
