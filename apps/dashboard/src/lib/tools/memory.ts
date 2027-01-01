/**
 * What keys take in memory, allocation by allocation. Redis 7.2 and Valkey 7.2 share one code base and
 * one answer. The sizes are Valkey's own source (BSD-3-Clause: object.c, dict.c, hashtable.c, entry.c,
 * listpack.c, quicklist.c, t_zset.c, fbtree_internal.h), with its default settings on 64-bit Linux, and
 * `memory.test.ts` holds them against `used_memory` of real servers. Redis 7.4 and later are never read.
 */
export type Server = "redis-7.2" | "valkey-9.2";
export type Type = "string" | "hash" | "list" | "set" | "zset";

export interface Shape {
  type: Type;
  keys: number;
  /** Bytes of a key's name. */
  key: number;
  /** Fields of a hash, or elements of the others. Strings have none. */
  items: number;
  /** Bytes of a hash's field name. */
  field: number;
  /** Bytes of a value, an element or a member. */
  value: number;
  /** The values are whole numbers of up to 18 digits. */
  numbers: boolean;
  ttl: boolean;
}
export interface Memory {
  /** All of it, and its three parts: what was stored, what Redis keeps beside it, and what the allocator rounds up to. */
  total: number;
  data: number;
  structure: number;
  rounding: number;
  perKey: number;
  /** How the value is kept, as OBJECT ENCODING says it. */
  encoding: string;
}

/** jemalloc's size classes: every 8 bytes to 64, then four to each doubling. */
export function sizeClass(n: number): number {
  if (n <= 64) return Math.max(8, Math.ceil(n / 8) * 8);
  const step = 2 ** (Math.floor(Math.log2(n - 1)) - 2);
  return Math.ceil(n / step) * step;
}

/** A text with its length before it and a 0 after it. */
const sds = (n: number, least = 0) => n + 1 + (n < 32 && !least ? 1 : n < 256 ? 3 : n < 65_536 ? 5 : 9);

/** Adds up allocations: `data` of the `n` bytes are the caller's own. */
class Sum {
  data = 0;
  structure = 0;
  rounding = 0;
  add(n: number, data = 0, times = 1) {
    const size = sizeClass(n);
    this.data += data * times;
    this.structure += (n - data) * times;
    this.rounding += (size - n) * times;
  }
  /** Bookkeeping with no allocation of its own to round. */
  plain(n: number) {
    this.structure += n;
  }
}

const pow2 = (n: number) => 2 ** Math.ceil(Math.log2(Math.max(1, n)));

/** Redis 7.2's table of `n` entries: a pointer a slot, and the old half-size table until enough writes moved it. */
function dict(n: number, steps: number): { slots: number; old: number } {
  const slots = Math.max(4, pow2(n));
  const old = slots / 2;
  return { slots, old: slots > 4 && (n - old) * steps < old * 0.632 ? old : 0 };
}

/** Valkey 9's table: buckets of 64 bytes with room for 7, and one more chained on where 7 isn't enough. */
function buckets(n: number, steps: number): number {
  const count = pow2(n / 7);
  const mean = n / count;
  let p = Math.exp(-mean);
  let chained = 0;
  for (let k = 1; k < 64; k++) {
    p *= mean / k;
    if (k > 7) chained += p * Math.ceil((k - 7) / 6);
  }
  const old = count / 2;
  const left = steps && old >= 1 && (n - 7 * old) * steps < old ? old : 0;
  return 64 * (count * (1 + chained) + left);
}

/** One entry of a listpack: its header, its bytes and its length again at the end. */
function packed(n: number, number: boolean): number {
  const body = number ? (n <= 2 ? 1 : n <= 3 ? 2 : n <= 4 ? 3 : n <= 6 ? 4 : n <= 9 ? 5 : 9) : n + (n < 64 ? 1 : n < 4096 ? 2 : 5);
  return body + (body <= 127 ? 1 : body < 16_384 ? 2 : body < 2_097_152 ? 3 : 4);
}

export function memory(s: Shape, server: Server): Memory {
  const nine = server === "valkey-9.2";
  const m = new Sum();
  const keys = Math.max(0, Math.round(s.keys));
  const items = Math.max(1, Math.round(s.items));
  const { value, field, numbers } = s;
  let encoding = "";

  // The key, its place in the main table, and when it expires.
  const keyText = sds(s.key);
  if (!nine) {
    m.add(keyText, s.key);
    m.add(24);
    if (s.ttl) m.add(24);
  }
  /** Valkey 9 keeps the key inside the value's own object. */
  const object = (inline = 0, data = 0) => (nine ? m.add(16 + (s.ttl ? 8 : 0) + 1 + keyText + inline, s.key + data) : m.add(16));

  if (s.type === "string") {
    if (numbers && value <= 18) {
      encoding = "int";
      // The number stands where the pointer would be.
      if (nine) m.add(16 + (s.ttl ? 8 : 0) + 1 + keyText, s.key + Math.min(8, value));
      else m.add(16, Math.min(8, value));
    } else if (nine) {
      const whole = 8 + (s.ttl ? 8 : 0) + 1 + keyText + sds(value, 1);
      if (whole <= 128) {
        encoding = "embstr";
        m.add(whole, s.key + value);
      } else {
        encoding = "raw";
        object();
        m.add(sds(value), value);
      }
    } else if (value <= 44) {
      encoding = "embstr";
      m.add(16 + sds(value, 1), value);
    } else {
      encoding = "raw";
      m.add(16);
      m.add(sds(value), value);
    }
  } else {
    object();
    const score = 5;
    const data = s.type === "hash" ? field + value : value;
    const each = packed(value, numbers) + (s.type === "hash" ? packed(field, false) : s.type === "zset" ? score : 0);
    const small = s.type === "hash" ? items <= 512 && field <= 64 && value <= 64 : items <= 128 && value <= 64;
    if (s.type === "set" && numbers && value <= 18 && items <= 512) {
      encoding = "intset";
      const width = value <= 4 ? 2 : value <= 9 ? 4 : 8;
      m.add(8 + items * width, items * width);
    } else if (s.type === "list") {
      const fit = Math.max(1, Math.floor((8192 - 7 - 8) / each));
      if (items <= fit) {
        encoding = "listpack";
        m.add(7 + items * each, items * value);
      } else {
        encoding = "quicklist";
        m.add(40);
        const full = Math.floor(items / fit);
        // A full node is given its 8 KB whether its entries fill it or not.
        m.add(Math.max(each + 7, Math.min(8192, 7 + fit * each)), fit * value, full);
        m.add(40, 0, full);
        if (items % fit) {
          m.add(7 + (items % fit) * each, (items % fit) * value);
          m.add(40);
        }
      }
    } else if (small) {
      encoding = "listpack";
      m.add(7 + items * each, items * data);
    } else if (nine) {
      m.add(56);
      m.plain(buckets(items, s.type === "zset" ? 2 : 1));
      if (s.type === "hash") {
        encoding = "hashtable";
        const whole = sds(field) + sds(value, 1);
        if (whole <= 128) m.add(whole, field + value, items);
        else {
          m.add(8 + sds(field, 1), field, items);
          m.add(sds(value), value, items);
        }
      } else if (s.type === "set") {
        encoding = "hashtable";
        m.add(sds(value), value, items);
      } else {
        encoding = "btree";
        m.add(16);
        m.add(sds(value + 8), value, items);
        // Leaves of 61. They end up full when members come in order of score and about 69% full when they
        // don't, so this is between the two. The nodes above them are half full.
        const leaves = Math.ceil(items / (61 * 0.82));
        m.add(512, 0, leaves);
        m.add(2048, 0, Math.max(1, Math.round(leaves / 31)));
      }
    } else {
      m.add(56);
      const t = dict(items, s.type === "zset" ? 2 : 1);
      m.plain(8 * (t.slots + t.old));
      m.add(sds(value), value, items);
      if (s.type === "hash") {
        encoding = "hashtable";
        m.add(sds(field), field, items);
        m.add(24, 0, items);
      } else if (s.type === "set") {
        encoding = "hashtable";
        // A slot holds its member itself, and only the ones that share a slot need an entry.
        m.add(16, 0, items - t.slots * (1 - Math.exp(-items / t.slots)));
      } else {
        encoding = "skiplist";
        m.add(24, 0, items);
        m.add(16);
        m.add(32);
        m.add(24 + 32 * 16);
        // A quarter of the nodes reach each next level.
        for (let level = 1; level < 16; level++) m.add(24 + 16 * level, 0, items * 0.75 * 0.25 ** (level - 1));
      }
    }
  }

  const table = keys === 0 ? 0 : nine ? buckets(keys, 0) * (s.ttl ? 2 : 1) : 8 * Math.max(4, pow2(keys)) * (s.ttl ? 2 : 1);
  const data = m.data * keys;
  const structure = m.structure * keys + table;
  const rounding = m.rounding * keys;
  const total = data + structure + rounding;
  return { total, data, structure, rounding, perKey: keys ? total / keys : 0, encoding };
}

/** Bytes as people say them, in the units Redis itself uses (1 KB is 1,024 bytes). */
export function bytes(n: number): string {
  const units = ["bytes", "KB", "MB", "GB", "TB"];
  let i = 0;
  for (; n >= 1024 && i < units.length - 1; i++) n /= 1024;
  return `${i === 0 ? Math.round(n).toLocaleString("en-US") : n.toLocaleString("en-US", { maximumFractionDigits: n < 10 ? 2 : n < 100 ? 1 : 0 })} ${units[i]}`;
}

export const EXAMPLE_SHAPE: Shape = { type: "string", keys: 1_000_000, key: 20, items: 20, field: 10, value: 40, numbers: false, ttl: false };
