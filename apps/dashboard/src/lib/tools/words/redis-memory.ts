import type { Words } from "./type";

export const words: Words = {
  h1: "How much memory your Redis keys take",
  lead: "Say what you store and how much of it. You get what Redis really uses, with everything it keeps beside your data.",
  read: {
    title: "Why it’s more than your data",
    text: [
      "Redis keeps a record for every key, a place for it in a table, and the length of every text. Then the allocator rounds each piece up to its next size. For a short value, all of that is more than the value itself.",
      "Small hashes, lists and sets are packed into one piece and cost almost nothing extra. Past a limit, Redis gives every element a record of its own, and the same data can take twice the memory.",
    ],
    table: {
      caption: "When a small collection stops being packed, by default",
      head: ["Type", "Packed up to", "And each element up to"],
      rows: [
        ["Hash", "512 fields", "64 bytes"],
        ["Set", "128 members, or 512 whole numbers", "64 bytes"],
        ["Sorted set", "128 members", "64 bytes"],
        ["List", "Always packed, in pieces of 8 KB", "8 KB"],
      ],
    },
  },
  mistakes: {
    title: "Before you pick a size",
    list: [
      { title: "No room above the data", text: "While Redis saves a snapshot, every page that’s written to exists twice. Leave a quarter free, and more when you write a lot." },
      { title: "One key for each small thing", text: "A million keys with one short value each cost far more than the same values as fields of 10,000 hashes. Try both here." },
      { title: "Long key names", text: "The name is stored with every key. 40 bytes less on 10 million keys is 400 MB." },
      { title: "used_memory and the process", text: "The system sees a bit more than Redis counts, because freed memory leaves holes. INFO memory calls it mem_fragmentation_ratio, and a little above 1 is normal." },
    ],
  },
  questions: [
    { q: "How much memory does one Redis key take?", a: "A key with a 20-byte name and a 40-byte text takes about 120 bytes in Redis 7.2, and about 97 in Valkey 9.2, when there are a million of them. An expiry adds about 33 bytes in both." },
    { q: "How good are these numbers?", a: "They add up every allocation the way the source code makes it. We held them against used_memory of real servers in 53 different shapes each, and they were within 2.1%. The one exception is a big sorted set in Valkey 9.2, which was within 5%, because its size depends on the order the members came in. Your own settings or a different allocator can change them." },
    { q: "How do I measure it on my own server?", a: "MEMORY USAGE key gives one key’s bytes, and INFO memory gives all of it. MEMORY USAGE leaves out the key’s place in the main table, which is about 10 bytes." },
    { q: "What about Redis 7.4 and 8?", a: "They aren’t here. Their source code has a different license, and we don’t read it. Redis 7.2 is the last version before that, and Valkey is the project that went on from it." },
  ],
  sources: [
    { name: "Valkey’s source, 7.2 and 9.2", url: "https://github.com/valkey-io/valkey" },
    { name: "Valkey, memory optimization", url: "https://valkey.io/topics/memory-optimization/" },
  ],
  roll: { text: "On roll, a Redis database that nobody uses costs only its storage.", href: "/products/redis", link: "Redis" },
};
