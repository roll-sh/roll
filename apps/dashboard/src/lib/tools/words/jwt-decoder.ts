import type { Words } from "./type";

export const words: Words = {
  h1: "Read what’s in a JWT",
  lead: "Paste a token to see who it’s for, when it stops working and whether its signature is right. It never leaves your browser.",
  read: {
    title: "The three parts of a token",
    text: ["A JWT is three pieces of text with dots between them: a header that says how it’s signed, a payload with the claims, and a signature. The first two are only encoded. Anybody who has the token can read them, without a key."],
    table: {
      caption: "The claims RFC 7519 defines",
      head: ["Claim", "What it means", "Check"],
      rows: [
        ["iss", "Who made the token", "It’s the issuer you trust"],
        ["sub", "Who it’s about", "The user exists"],
        ["aud", "Who it’s meant for", "It’s you, or refuse it"],
        ["exp", "When it stops working, in seconds since 1970", "It’s still ahead"],
        ["nbf", "When it starts working", "It has passed"],
        ["iat", "When it was made", "Not in the future"],
        ["jti", "The token’s own id", "You didn’t cancel it"],
      ],
    },
  },
  mistakes: {
    title: "What lets the wrong people in",
    list: [
      { title: "Decoding without verifying", text: "Anybody can write a token that says they’re an admin. Only the signature shows who made it, so check that before you read a claim." },
      { title: "Taking the algorithm from the token", text: "The header is the sender’s word. If your server accepts HS256 where you use RS256, your public key becomes the secret, and everybody has that. Name the algorithm in your own code." },
      { title: "Milliseconds in exp", text: "Date.now() gives milliseconds and JWTs count seconds. The token then expires in about 57,000 years. Divide by 1000." },
      { title: "A short HS256 secret", text: "Whoever has one token can try secrets against it offline, as fast as they like. Use 32 random bytes." },
    ],
  },
  questions: [
    { q: "Is it safe to paste a JWT here?", a: "The token is decoded and checked in your browser. It isn’t sent, stored or put in the page’s address, and the page’s security policy allows connections only to roll itself. A live token still works like a password, so be careful where else you paste it." },
    { q: "Can a JWT be decoded without the secret?", a: "Yes. The header and the payload are base64url, which is a way of writing text and hides nothing. The secret is needed only to make the signature, or to check it." },
    { q: "Which signatures can this page check?", a: "HS256, HS384 and HS512 with a secret, and RS, PS and ES in 256, 384 and 512 and Ed25519 with a public key. The key can be a PEM, a JWK or a whole JWKS, where it picks the one the token’s kid names." },
    { q: "How do I cancel a JWT before it expires?", a: "A token by itself can’t be taken back. Keep a list of cancelled jti values and check it, or let tokens live a few minutes and renew them." },
  ],
  sources: [
    { name: "RFC 7519, JSON Web Token", url: "https://www.rfc-editor.org/rfc/rfc7519.html" },
    { name: "RFC 7518, algorithms", url: "https://www.rfc-editor.org/rfc/rfc7518.html" },
    { name: "RFC 8725, best practices", url: "https://www.rfc-editor.org/rfc/rfc8725.html" },
  ],
};
