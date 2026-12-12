/** Key types an OpenSSH public key line starts with (what roll's SSH CAs sign). */
const KEY_TYPE = /^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(256|384|521)|sk-ssh-ed25519@openssh\.com|sk-ecdsa-sha2-nistp256@openssh\.com) [A-Za-z0-9+/]+={0,3}( .*)?$/;

/**
 * Why `text` isn't one OpenSSH public key line, in a person's words, or null when it is. A private
 * key is refused before it leaves the browser: only the `.pub` line goes to roll.
 */
export function publicKeyProblem(text: string): string | null {
  const t = text.trim();
  if (/PRIVATE KEY/.test(t)) return "That's a private key: it never leaves your machine. Paste the .pub line next to it.";
  if (t.includes("\n")) return "One key line only.";
  if (!KEY_TYPE.test(t)) return "Not an OpenSSH public key line (ssh-ed25519 AAAA…, ecdsa-sha2-…, ssh-rsa …).";
  return null;
}
