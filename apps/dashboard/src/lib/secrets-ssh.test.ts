import { expect, it } from "vitest";
import { publicKeyProblem } from "./secrets-ssh";

/** Only a public key line goes to roll to be signed: a private key pasted by mistake stays here. */
it("takes a public key line and refuses a private key before it's sent", () => {
  expect(publicKeyProblem("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl ada@laptop")).toBeNull();
  expect(publicKeyProblem("-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----")).toMatch(/private key/);
  expect(publicKeyProblem("hello")).toMatch(/Not an OpenSSH public key/);
});
