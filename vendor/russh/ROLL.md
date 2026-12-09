# russh 0.65.4, patched

This is upstream `russh` 0.65.4 from crates.io (git `4977b1afba8802137ac93f3e2c8bf916c35f437c`,
`russh/`), used through `[patch.crates-io]` in the root `Cargo.toml`. roll apps' SSH listener
(`crates/apps-control/src/ssh.rs`) is its only user. The first commit that adds this directory is
the package exactly as published; the one change is on top of it, marked `roll:`:

- `src/server/mod.rs` and `src/server/encrypted.rs`: `VerifiedPublicKey` gains
  `security_key: Option<SecurityKeySignature>`, the flags and counter of a security key's
  signature (`sk-ssh-ed25519@openssh.com`, `sk-ecdsa-sha2-nistp256@openssh.com`; OpenSSH's
  PROTOCOL.u2f). russh verified those signatures already, flags and counter included, but didn't
  hand them to `Handler::auth_publickey`, so a server couldn't refuse a signature made without a
  touch (the user-presence flag, `0x01`), as sshd does. The field is additive (the struct is
  `#[non_exhaustive]`), and nothing else in russh changed.

Drop this copy, and the `[patch.crates-io]` line, once a russh release hands
`auth_publickey` the signature's flags; then point `ssh.rs` at upstream's field.
