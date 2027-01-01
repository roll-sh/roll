import type { Words } from "./type";

export const words: Words = {
  h1: "Make a secret nobody can guess",
  lead: "Passwords, hex and base64 keys, and UUIDs. Your browser makes each one, and it isn’t sent or kept anywhere.",
  read: {
    title: "How strong is strong enough",
    text: ["Strength is counted in bits. Each bit more doubles the work of guessing. 128 bits can’t be guessed with any computer there is, so a longer key than that is for the algorithm that asks for it. The times here assume a million million guesses a second, which takes a stolen list of hashes and a rack of graphics cards."],
    table: {
      caption: "What to use for what",
      head: ["For", "Make", "Bits"],
      rows: [
        ["A session secret, or AUTH_SECRET", "Base64 key, 32 bytes", "256"],
        ["Signing JWTs with HS256", "Base64 key, 32 bytes", "256"],
        ["Encrypting with AES-256", "Hex or base64 key, 32 bytes, exactly", "256"],
        ["A webhook’s signing secret", "Hex key, 32 bytes", "256"],
        ["A database password in a URL", "Password, 24 characters, no symbols", "143"],
        ["An id in a database", "UUID v7", "74, and its time"],
      ],
    },
  },
  mistakes: {
    title: "Easy to get wrong",
    list: [
      { title: "Bytes and characters", text: "A 32-byte key is 64 characters in hex and 44 in base64. A program that wants 32 bytes has to decode it first, or it gets a different key." },
      { title: "Symbols in a URL", text: "An @, : or / in a database password breaks its connection string. Leave symbols out and make it longer." },
      { title: "A UUID as a password", text: "A v4 has 122 random bits, but UUIDs end up in logs and addresses because nobody treats them as secret. Use a key." },
      { title: "Math.random()", text: "Its next number can be worked out from the ones before. This page uses crypto.getRandomValues, which the browser takes from the system’s own source." },
    ],
  },
  questions: [
    { q: "Is it safe to make a secret on a website?", a: "On this one, the value is made by your browser’s own generator and never leaves the page: it isn’t sent, stored or put in the address. If you’d rather trust no page with a key, copy the command under the value and run it in your terminal." },
    { q: "How long should a secret key be?", a: "32 random bytes, which is 256 bits. That’s what AES-256 and HS256 ask for, and it’s enough for everything else." },
    { q: "What is the difference between UUID v4 and v7?", a: "A v4 is random. A v7 starts with the time it was made, to the millisecond, so ids made later sort after the earlier ones and a database index stays compact. It also tells whoever sees it when the row was made." },
    { q: "How long should a password be?", a: "16 random letters and digits have 95 bits, which is plenty for a login. For one you have to type, a few random words are easier." },
  ],
  sources: [
    { name: "RFC 9562, UUIDs", url: "https://www.rfc-editor.org/rfc/rfc9562.html" },
    { name: "RFC 7518, keys for HS256", url: "https://www.rfc-editor.org/rfc/rfc7518.html#section-3.2" },
  ],
  roll: { text: "roll secrets set SESSION_SECRET --generate makes one and stores it on roll, so there’s nothing to copy.", href: "/products/secrets", link: "Secrets" },
};
