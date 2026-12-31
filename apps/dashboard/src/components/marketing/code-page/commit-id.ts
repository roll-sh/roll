/** Commit ids worked out in the page, the way git makes them. */

const rotate = (x: number, by: number) => (x << by) | (x >>> (32 - by));

/** SHA-1, which git names its commits with (the browser's own is asynchronous, and only on https). */
function sha1(bytes: Uint8Array): string {
  const padded = new Uint8Array((((bytes.length + 8) >> 6) + 1) * 64);
  padded.set(bytes);
  padded[bytes.length] = 0x80;
  const view = new DataView(padded.buffer);
  view.setUint32(padded.length - 4, bytes.length * 8);
  const hash = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
  const w = new Int32Array(80);
  for (let at = 0; at < padded.length; at += 64) {
    for (let i = 0; i < 16; i++) w[i] = view.getInt32(at + i * 4);
    for (let i = 16; i < 80; i++) w[i] = rotate(w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16], 1);
    let [a, b, c, d, e] = hash;
    for (let i = 0; i < 80; i++) {
      const [k, f] =
        i < 20 ? [0x5a827999, (b & c) | (~b & d)]
        : i < 40 ? [0x6ed9eba1, b ^ c ^ d]
        : i < 60 ? [0x8f1bbcdc, (b & c) | (b & d) | (c & d)]
        : [0xca62c1d6, b ^ c ^ d];
      const next = (rotate(a, 5) + f + e + k + w[i]) | 0;
      [a, b, c, d, e] = [next, a, rotate(b, 30), c, d];
    }
    [a, b, c, d, e].forEach((v, i) => (hash[i] = (hash[i] + v) | 0));
  }
  return hash.map((x) => (x >>> 0).toString(16).padStart(8, "0")).join("");
}

/** git's own empty tree: nobody changes a file here. */
const TREE = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/** The id git gives this commit. `time` is in seconds. */
export function commitId({ parent, author, time, message }: { parent: string | null; author: string; time: number; message: string }): string {
  const who = `${author} <${author.toLowerCase()}@example.com> ${time} +0000`;
  const enc = new TextEncoder();
  const body = enc.encode(`tree ${TREE}\n${parent ? `parent ${parent}\n` : ""}author ${who}\ncommitter ${who}\n\n${message}\n`);
  const head = enc.encode(`commit ${body.length}\0`);
  const all = new Uint8Array(head.length + body.length);
  all.set(head);
  all.set(body, head.length);
  return sha1(all);
}
