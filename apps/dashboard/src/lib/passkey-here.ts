import { accountsApi } from "./accounts-api";
import { creationOptions, credentialJSON } from "./webauthn";

/** The browser and system a user agent names: "Safari on macOS". */
export function browserName(ua: string): string {
  const name = /Edg\//.test(ua) ? "Edge" : /Chrome\//.test(ua) ? "Chrome" : /Firefox\//.test(ua) ? "Firefox" : /Safari\//.test(ua) ? "Safari" : "A browser";
  const os = /Mac OS X/.test(ua) ? "macOS" : /Windows/.test(ua) ? "Windows" : /Android/.test(ua) ? "Android" : /iPhone|iPad/.test(ua) ? "iOS" : /Linux/.test(ua) ? "Linux" : "";
  return os ? `${name} on ${os}` : name;
}

/** Make a passkey in this browser and add it to the person's account, named after the browser. Throws what the browser or roll said (`passkeyProblem` puts it in words). */
export async function addPasskeyHere(): Promise<void> {
  const o = await accountsApi.passkeyOptions();
  const made = (await navigator.credentials.create({ publicKey: creationOptions(o.publicKey) })) as PublicKeyCredential | null;
  if (!made) throw new Error("No passkey was made.");
  await accountsApi.addPasskey(o.id, browserName(navigator.userAgent), credentialJSON(made));
}
