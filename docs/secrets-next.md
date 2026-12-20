# roll secrets: Next

The ranked work list and the log of roll secrets' review rounds. It's internal: the product's documentation is [secrets.md](secrets.md).

## Next

**State, 2026-12-20 16:30 CET: wound down on the operator's word.** This thread is stopped. Nothing of it runs, and nothing new is started without the operator's yes. Since #3084:
- #3092 (SECURITY), the 95th review's fixes:
  - `proxied_only` has three states, so an admin's off is kept, and turning it off needs a session.
  - Renewing someone else's lasting row takes the operator or an admin's session, never a token with no person.
  - Approvers are checked before the write (`prime_lasting`), with only a compare-and-swap inside it.
  - People see and renew their own rows (`?mine=true`).
  - Turning ends on spreads them over the term's last fifth, uncapped, inside the policy's write.
  - Registrations that are listed always get an end.
  - Deleting a registration removes its lasting rows; `secrets-lasting-orphans` cleared the old ones.
  - Lapsed identities' grants are revoked.
  - Uses flush only in the sweep.
  - Reminders are one mail per person, environment and day.

**Parked, not landed: SCEP (RFC 8894)**, branch `secrets-scep` at 13d91674f3, no PR.
- **Built:** GetCACaps, GetCACert and PKIOperation (PKCSReq, RenewalReq).
  - A per-CA RSA RA key, sealed, separate from the CA key.
  - `roll_crypto::envelope` on aws-lc, with implicit rejection.
  - A bounded BER/CMS reader of its own.
  - `scep_bindings` with EST's rules, and an Intune-style validation webhook through rolld's guarded client.
  - CLI, dashboard panel, MCP tool, catalogue and docs.
- **Tested:** `tests/scep.rs`, an independent client written from the RFC. sscep 0.10 enrolled and renewed against it in Docker.
- **Why parked:** it's large and touches cryptography, and the wind-down allows no cold review. It should get one before it lands.
- **Still to do before landing:**
  - The cold review.
  - `pnpm test:mcp-sweep` and `pnpm test:code` (it adds a tool and catalogue rows).
  - `coverage_map`: it can't compile on main (`ROUTERS: [&str; 35]` lists 36 since #3097 and #3090), which isn't this branch's.
  - A rate limit on webhook calls per binding (anyone who knows a webhook binding's URL can make roll post to it).
  - Answering a retransmitted transaction id with the same certificate.
  - No PATCH for bindings yet.

**A note on migration `-3`:** rows it recorded on roll.sh for projects that turned approvals on after `-2` can't be picked out automatically. The comment on `-3` in `lib.rs` says how to find candidates to read.

Ranked next (each on the operator's yes):
1. Multi-region phase 3 (the deny ledger, which also closes revocations in a read region) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.**
2. SCEP: review, then land (above).
3. A dashboard control for `lasting_days` and `unused_after_days`, and bulk renewal under one approval (S–M).
4. Bound `roll://` references on the lasting-access list (M).
5. CMP after SCEP (L). Serving reads through a home outage (L, after phase 3).

**State, 2026-12-20 10:20 CET.** The ninety-fourth review is done (#3062, with EST and approvals traced end to end; no High), and every finding from it is fixed on main. Lasting access can now expire. Since #3065:
- #3075: lasting access that expires and is renewed.
  - A protected environment that asks for approved reveals can set `lasting_days`. Every lasting approval there then ends, checked through one helper (`lasting::lapsed`) that every kind's check calls.
  - The row's person renews it under a new approval (`POST …/lasting-access/{registration}/{id}/renew`, `roll secrets envs renew-lasting`). Approvers and the person are mailed a week before the end.
  - Each lasting-access row shows its last use (from existing records, or `lasting_uses`, written at most hourly), and `unused` after `unused_after_days`.
- #3083 (SECURITY), the 94th's fixes:
  - Medium:
    - EST bindings can be proxy-only. That's set by the binding's first proxied use, or by an admin, and refuses direct requests. Every new-key reenroll through a proxy needs a v2 proof.
    - Address proxies are single hosts, and a new key through one also needs the password.
  - Low: withdraw checks that the approval is live and mails the requester; spending an approval must update its row; every approval is checked against its approver's standing at use (`stand.rs`); the dashboard shows which request holds an approval.
  - `-3` is narrowed. Rows it wrongly recorded on roll.sh can't be picked out exactly; the comment on `-3` says how to find candidates to read.

Ranked next:
1. Multi-region phase 3 (the deny ledger, which also closes revocations in a read region) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.**
2. The ninety-fifth review (cold, read only): #3075 and #3083, with lasting access end to end (every kind's end, renewals, uses) and `stand.rs`.
3. In progress: SCEP for Intune and Jamf fleets, on EST's CAs, bindings and proxies (L); CMP after it.
4. A dashboard control for `lasting_days` and `unused_after_days` (S).
5. Bound `roll://` references on the lasting-access list: the products that bind them report their bindings' makers (M).
6. Serving reads through a home outage (L, after phase 3).

**State, 2026-12-20 02:00 CET.** The ninety-third review is done (#3050 and #3055), and every finding from it is fixed on main. Since #3057:
- #3060: main's red roll-access test. #3050's session-shaped rule refused the test's fake cookie; the test now makes a session-shaped one. Lesson: a change to roll-auth's gate runs `cargo test -p roll-access --test access`, which main's CI doesn't.
- #3062 (SECURITY), the 93rd's fixes:
  - High: a proxied EST reenroll follows the binding's `renew_same_key`. A `v=2` proxy proof covers a SHA-256 of the body, and it's required for an enrolment that checks a device certificate and for a proxied reenroll onto a new key. v1 still works elsewhere.
  - Medium:
    - Whether anything is in front of rolld is decided by roll-access's `edge()`, so address proxies are refused on roll.sh; loopback and link-local are refused everywhere.
    - The nginx snippet verifies roll and sends SNI.
    - A held approval lasts 14 days, its decider can withdraw it, and its approver is checked again when it's spent.
    - Migration `-3` records links for projects that were deleted when `-2` ran.
  - Low: XFCC escapes and repeated keys; the CA's own certificates refused as `client_issuer`; docs on what an IDevID proves.

Ranked next:
1. Multi-region phase 3 (the deny ledger, which also closes revocations in a read region) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.**
2. The ninety-fourth review (cold, read only): #3062, with EST end to end (direct, proxied v1 and v2, IDevID enrolment) and approvals end to end (look, lasting, held, withdrawn).
3. In progress: lasting access that expires and is re-approved (`lasting_days`), with each lasting-access row's last use, and unused ones flagged (M).
4. SCEP and CMP for Intune and Jamf fleets, on EST's proxies and bindings (L).
5. Bound `roll://` references on the lasting-access list: the products that bind them report their bindings' makers (M).
6. Serving reads through a home outage (L, after phase 3).

**State, 2026-12-19 21:30 CET.** The ninety-second review is done (#3024, #3037 and #3038, read together; no High), and every finding from it is fixed on main. EST through a trusted TLS proxy is built. Since #3040:
- #3050 (SECURITY), the 92nd's fixes:
  - Medium:
    - A change request holds its author's lasting approval while it's open or approved (`held_by`), instead of losing it after an hour. Applying uses it, or refuses with `author_lasting_approval_required`, which names the author and offers the applier no Ask.
    - A request that moves a referencing key asks for the author's approval when it's opened.
    - A request opened by a token that has since been revoked goes stale.
  - Low:
    - Opening such a request asks the author's step-up on the target.
    - Audit rows name the author.
    - A region forwards home only cookies shaped like sessions.
    - Writes outside roll secrets ignore a malformed `X-Roll-Min-Seq`.
    - The dashboard forgets its seqs on sign-out.
    - Digests memoize link lookups.
    - The links migration includes projects in their recovery window.
    - Health's code check asks `acting_may` for a session too, through roll apps' `person_reach` (#3034).
  - Not done: roll-access applies no agent rules to a session, so a session's MCP call isn't held to them anywhere. That would be roll-access's policy change.
- #3055: EST through a trusted TLS-terminating proxy.
  - A CA's proxies (HMAC with a one-time nonce, or a source-address allowlist where rolld isn't behind a CDN) pass the device's verified client certificate. The certificate comes as nginx's escaped PEM or Envoy's XFCC.
  - A certificate header with no valid proof is refused.
  - A proxied reenroll proves the old key with the certificate itself.
  - A binding may require a device certificate from named issuers (IDevID / 802.1AR) at enrol.
  - nginx and Envoy snippets are in the docs.

Ranked next:
1. Multi-region phase 3 (the deny ledger, which also closes revocations in a read region) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.**
2. The ninety-third review (cold, read only): #3050 and #3055. In EST, whether the proxy's HMAC should cover the body (a CSR swapped between the proxy and roll), and the proxied rekey.
3. In progress: lasting access that expires and is re-approved (`lasting_days`), with each lasting-access row's last use, and unused ones flagged (M).
4. SCEP and CMP for Intune and Jamf fleets, on EST's proxies and bindings (L).
5. Bound `roll://` references on the lasting-access list: the products that bind them report their bindings' makers (M).
6. Serving reads through a home outage (L, after phase 3).

**State, 2026-12-19 14:00 CET.** The ninety-first review is done (#3017, with approved reveals traced end to end again), and every finding from it is fixed on main. roll MCP's fleet hop landed (#3016), which closes the 88th's H1 and the 89th's H2. Since #3018:
- #3024 (SECURITY), the 91st's fixes:
  - High: the migration that records links made before roll recorded them now runs project by project. A project whose key won't open defers only itself, and once it's done no start opens every project's key again.
  - Medium:
    - A previews environment can't be renamed, or have its expiry changed, by anyone but roll previews.
    - A change request that adds a link into an environment that asks for approved reveals needs its author's lasting approval, spent when it's applied. A token with no person never stands in for a gated author.
    - The every-read check on trusted ephemeral environments costs one query when the project has no gated environment, and opens the data key only for rows from before `refs`.
  - Low: digests skip unrecorded references; people see why an unheld environment withheld its keys; rows nobody made read "made before"; the label refusal says what to do; restores skip previews' environments quietly.
- #3037: read-your-writes for writes outside secrets' router. One stamp layer at the home covers roll-access (tokens, rules, OAuth, workload grants), accounts (sign-ins, step-up), the workspace (members, roles) and the products that write into secrets in process (apps, search, previews). A token or session the region's replica doesn't know yet goes home instead of answering 401. `roll` and the dashboard keep the seq too.
  - Documented, not fixable without phase 3: a revocation, sign-out or removed member that a read region's replica hasn't replayed is still honoured there, for up to 60 s for names and metadata and about 5 s for values. The deny ledger closes it.
- #3038 (roll MCP's gap review 17, item 4): a person's `health?code=true`, and dismissing an `unreferenced` finding, asks roll code whether they can read each repository on the canvas: by the person for a session, and through the gate and then roll code for a token. It no longer asks their session grant, which holds no `code` rules. This found that `Access::acting_may` can't decide a session on roll code; the watchdog passed that on for roll apps' half of the item.

Ranked next:
1. Multi-region phase 3 (the deny ledger, which also closes revocations in a read region) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.**
2. The ninety-second review (cold, read only): #3024, #3037 and #3038, the stamp layer across every product, and `may_read`'s two paths.
3. EST through a trusted TLS-terminating proxy, then SCEP and CMP for Intune and Jamf fleets (L).
4. Lasting access that expires and is re-approved, with each lasting-access row's last use, and unused ones flagged, as Infisical, Vault and AWS's access analyzer do (M).
5. Bound `roll://` references on the lasting-access list: the products that bind them report their bindings' makers (M).
6. Serving reads through a home outage (L, after phase 3).

**State, 2026-12-19 04:00 CET.** The ninetieth review is done (#3009 and #3010, read together), and every finding from it is fixed on main. Since #3011:
- #3017 (SECURITY, the 90th's H1): every trusted ephemeral environment is checked at every read, not only roll previews' labelled ones, and the `preview` label is roll previews' alone (anyone else setting, changing or removing it gets 403). A trusted ephemeral environment on a base that asks for approved reveals is lasting access (kind `base`): creating one needs a lasting approval for exactly that base, never a look, and it's listed for approvers with "Delete environment". Those already there are recorded as made before.
  - Medium: references in rows from before `refs` was stored are recorded too (opened with the project's key, only the references kept), so they keep resolving. A writer's own approved reference no longer drops a preview to untrusted.
  - Low:
    - Deleting a folder matches subfolders exactly, not by `LIKE`.
    - A recovered environment keeps its references.
    - Digests leave out unrecorded links.
    - A second migration catches links old nodes wrote while #3010 deployed.
    - The waiting-read cap groups IPv6 by /56.
- Open, roll MCP's: `fix/mcp-mark-fleet-hop`, as below.

Ranked next:
1. Multi-region phase 3 (the deny ledger) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.**
2. The ninety-first review (cold, read only): #3017, the every-read check's cost on trusted environments, and what's left by design (a change request a person-less token applies; links made while the protection was off).
3. Read-your-writes for writes outside secrets' router (a new project token from roll-access, other products' in-process writes) and the dashboard (S).
4. Bound `roll://` references on the lasting-access list: the products that bind them report their bindings' makers (M).
5. EST through a trusted TLS-terminating proxy, then SCEP and CMP for Intune and Jamf fleets (L).
6. Serving reads through a home outage (L, after phase 3).

**State, 2026-12-19 00:20 CET.** The eighty-ninth review is done (#2984 onward, cold, with previews' trust traced end to end). Every finding roll secrets owns is fixed on main; roll MCP's fleet hop is still theirs to land. Since #2999:
- #3010 (SECURITY, the 89th's H1, pre-existing): a value's reference into an environment that asks for approved reveals (`${production.DB_URL}` written in staging), or a folder importing one of its folders, is lasting access (kinds `value-reference` and `import`). A person's new one needs a lasting approval for exactly that link, never a look, and is recorded in the write that makes it (`gated_links`). The resolver hands a value through such a link only while it's recorded, to every reader: people, runtimes, tokens, identities and the operator. Links already there when the protection is turned on, or on deploy for environments that already ask, are recorded as made before. Approvers see them on the lasting-access list.
- #3009, the 89th's other findings:
  - Medium: roll secrets itself asks, at every read of a trusted preview's environment, whether a rule still holds a lasting approval for what it reads in a gated environment, so a preview roll apps wakes from its kept template no longer keeps gated values for up to an hour. Previews' refusals carry `project`, and its rules form offers Ask for each waiting rule.
  - Low:
    - Approvals are spent inside the write that records a preview rule, after previews' conflict check. A kept rule its saver can't reveal is answered as waiting, not dropped.
    - ACME's "not due" answer says nothing about the certificate, with `Retry-After` to the hour.
    - The waiting-read cap counts an IPv6 client by its /64.
    - Clients drop a kept seq once the home is a minute behind it.
    - The home reuses its read seq for 100 ms.
    - The CLI prints the ask hint for any product's refusal.
- Open, roll MCP's: `fix/mcp-mark-fleet-hop` (the 88th's H1, the 89th's H2). Until it lands, an agent on a person's session forwarded across a fleet hop, or through roll code's own `/v1/code/mcp`, isn't marked as MCP in secrets.

Ranked next:
1. Multi-region phase 3 (the deny ledger) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.**
2. The ninetieth review (cold, read only): #3009 and #3010 together. Which ephemeral environments are trusted and with what base (a non-preview one based on a gated environment; previews' `preview` label, which a writer can remove). Every write path that moves a reference. `gated_links::drop_folder`'s `LIKE` with `_` in a folder (fails closed).
3. Bound `roll://` references on the lasting-access list: the products that bind them report their bindings' makers (M).
4. Read-your-writes for writes outside secrets' router (a new project token from roll-access, other products' in-process writes) and the dashboard (S).
5. EST through a trusted TLS-terminating proxy, then SCEP and CMP for Intune and Jamf fleets (L).
6. Serving reads through a home outage (L, after phase 3).

**State, 2026-12-18 16:50 CET.** The eighty-eighth review is done (#2950 to #2976, read together). It found no new high in those PRs; its findings in older code are fixed on main, apart from roll MCP's half. Since #2977:
- #2984: read-your-writes in the Go, Python, Java, .NET and Ruby clients (each keeps the newest `X-Roll-Seq` and sends it back; no surface change), and `x-roll-seq` exposed to browsers.
- #2993, the 88th's fixes:
  - Medium: a person can ask from any product's refusal. roll search, roll code and the MCP gateway carry `roll_auth::Approval` (code, `lasting`, `project`), and the dashboard asks from any route. Read-your-writes no longer writes per request: a write's answer names the beacon's next beat, read-only. `lasting_in` refuses a call through roll MCP itself.
  - Low: a cap on waiting reads per client address in a region; home reads carry `X-Roll-Seq`; one bad sync no longer breaks the lasting-access list; ACME `rateLimited` carries `Retry-After`, and the renewal check runs at new-order.
- #2987 (SECURITY, the 88th's H2, with roll previews): previews' rules that let trusted previews read an environment asking for approved reveals (`secrets.base`, each reference, under `allow_production`) need a lasting approval for exactly that rule (kind `preview`), listed for approvers with "Turn off". A rule without one, or a preview's own variable naming such an environment (now refused), makes the preview resolve untrusted.
- Open, roll MCP's: `fix/mcp-mark-fleet-hop` carries the MCP mark across a fleet hop for a person's session, and from roll code's own `/v1/code/mcp` (the 88th's H1). Until it lands, an agent on a person's session forwarded to another node, or through `/v1/code/mcp` on a fleet, arrives unmarked.

Ranked next:
1. Multi-region phase 3 (the deny ledger) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.**
2. Bound `roll://` references on the lasting-access list: the products that bind them report their bindings' makers (M).
3. Read-your-writes for writes outside secrets' router (a new project token from roll-access, other products' in-process writes) and the dashboard (S).
4. EST through a trusted TLS-terminating proxy, then SCEP and CMP for Intune and Jamf fleets (L).
5. Serving reads through a home outage (L, after phase 3).
6. The eighty-ninth review (cold, read only): #2984 onward, with previews' trust end to end and every product's refusal carrying an ask.

**State, 2026-12-17 23:20 CET.** The eighty-seventh review is done (#2931 to #2944, read together, with approved reveals traced end to end again), and every finding from it is fixed on main. It found no high. Since #2941:
- #2944: a promote checks values it copies through imports or a base against their own environments' approvals; a sync's or backup's whole-target digest is keyed (HKDF from the deployment key); inventory device certificates count per device (two at most), not against `CSR_MAX`.
- #2950, the 87th's fixes:
  - Medium: an inventory device gets at most five certificates a day, none while its newest has over half its life left (each renewal had added a CRL entry without limit). The dashboard offers "Ask" for lasting access on every route (syncs, identities, gateways, backup schedules), not only environment routes.
  - Low: new-order no longer tells an account without a binding whether a device is inventoried (checked after the attestation); shortening a device's inventory end revokes what outlives it; a gated promote uses its approvals in its own write; the lasting-access list's `bound` matches the request's; gateway identities ask for lasting access.
- roll MCP's #2933 (the 87th's M2): a call through roll MCP never uses an approval, look or lasting.
- #2959: read-your-writes across read regions. Writes answer `X-Roll-Seq`; a read sending `X-Roll-Min-Seq` is served in a region only once it has that write, else waits up to 1 s and goes home. The CLI keeps the seq across processes for two minutes.
- #2974 (SECURITY) with roll apps' #2952: roll code, roll search, roll MCP's gateway and roll apps mark their calls into secrets through MCP (`roll_auth::mcp::through_mcp_server`: `McpCall` or `AgentCall`), so an agent can't spend a person's approval through another product.
- #2976: a sandbox copy refuses a protected environment before an approval can be used up.
- In progress, roll MCP's: `fix/mcp-mark-fleet-hop` carries the MCP mark across a fleet hop for a person's session too (a signed cluster attribute). Until it lands, a session used through MCP and forwarded to another node arrives unmarked.

Ranked next:
1. Multi-region phase 3 (the deny ledger) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.**
2. Read-your-writes in the Go, Python, Java, .NET and Ruby clients (internal bookkeeping, no surface change), and `x-roll-seq` in CORS's exposed headers (S).
3. Bound `roll://` references on the lasting-access list: the products that bind them report their bindings' makers (M).
4. EST through a trusted TLS-terminating proxy, then SCEP and CMP for Intune and Jamf fleets (L).
5. Serving reads through a home outage (L, after phase 3).
6. The eighty-eighth review (cold, read only): #2950 onward, the MCP mark across every product, and read-your-writes.

**State, 2026-12-17 08:45 CET.** The eighty-sixth review is done (#2892 to #2929, read together), and every finding from it is fixed on main. It found two highs: an attestation chain that took a device's own attested certificate as an issuer, and a workload identity's lasting approval that didn't cover who logs in as it. Since #2900:
- #2911: ACME `device-attest-01` (draft-10) for Apple's Managed Device Attestation and Android Key Attestation. The vendor roots are pinned in the code, compared with the vendors' published copies; a `*.pem` ignore rule had hidden them, and the PR un-ignores their folder.
- #2917: a change's blockers and notices read its credentials' validity answers once (a roll code flake the watchdog relayed).
- #2923: approvers see what reads a protected environment as people (`…/lasting-access`): syncs, identities, hosts, shares, gateways and, since #2940, backup schedules. Each shows the lasting approval it was made under, or none, with a stop action.
- #2929: a CA's device inventory. Accounts without an External Account Binding may order only inventoried devices, still attested, so stock Apple MDM payloads enroll with no proxy. Removing a device revokes what it got.
- #2931 (SECURITY, the 86th's H2): an attestation chain's issuers are CAs. A certificate carrying a device's own attestation fields never issues, `cA`/`pathLen`/`keyCertSign` are honoured, and a leaf is never a CA. Before this, one real Android device's attested key could sign a certificate claiming another device's serial.
- #2940 (SECURITY), the 86th's other findings:
  - High: an identity's lasting approval carries its trust (issuer, subject, claims, pinned keys, addresses). Re-keying and bootstrap tokens ask for an approval of their own.
  - Medium: scheduled backups are lasting access (asked, listed, paused when the protection turns on). Inventory misses all answer alike and probes are capped (IPv6 by /64). A gated promote out of a gated environment uses a `promote` approval.
  - Low: `use_once` keeps the gate; a sync's whole target is bound into its digest; a device's inventory end caps its certificate; Google's revocation list is fetched one at a time with backoff; an optional Android app allowlist.
- Open, roll MCP's: #2933 (gap review 15) refuses reveals and lasting registrations through MCP in gated environments, so an agent never spends a person's approval. Until it lands, an agent on a person's session can.

Ranked next:
1. Multi-region phase 3 (the deny ledger) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.**
2. A promote's values that reach its source through imports or a base: checked against their own environment's approvals (pre-existing; found while fixing the 86th's M3) (S).
3. The lasting digest's whole-target binding as a keyed hash (the deployment's audit key), so a short webhook token can't be guessed from a stored digest (S).
4. Bound `roll://` references on the lasting-access list: the products that bind them report their bindings' makers (M).
5. Inventory-issued certificates counted against the inventory, not `CSR_MAX` (S).
6. Read-your-writes across regions (S–M), and serving through a home outage (L, after phase 3).
7. EST through a trusted TLS-terminating proxy, then SCEP and CMP for Intune and Jamf fleets (L).
8. The eighty-seventh review (cold, read only): #2931 onward, and approved reveals end to end once more.

**State, 2026-12-16 20:10 CET.** The eighty-fifth review is done (#2848 to #2864, read together), and every finding from it is fixed on main. It found two highs, both ways around approved reveals: through roll apps, and through registrations that read as their maker. Since #2849:
- #2857: the local agent keeps certificates on disk (`--cert CA:NAMES=DIR`, renewed before they end, `--once`), and the injector has an init-only mode (`mode: init`, `cert.NAME`).
- #2864: approved reveals. A protected environment can make each reveal a person makes there wait on another person's approval: one call within an hour. Machines never wait.
- #2877: `reveal-requests` got its help heading. #2864 had left main's roll-cli unit test red, so `cargo test -p roll-cli --bins` now runs before landing any CLI command.
- #2881: agent templates read more folders (`with folder "ENV" "/path"`), each read by the agent's own login. A CA that lists environments signs for a login that can write one of them.
- #2885, the 85th's fixes for the agent:
  - a certificate, its key and chain change as one set (a `..data` symlink swap), so a full disk or a crash leaves the previous set whole;
  - renewal is timed from the certificate's own dates, with a 30 s floor and wall-clock checks after a suspend;
  - init-mode certificates need a lifetime;
  - privileged or ptrace-capable ephemeral containers are refused in injected pods.
- #2892, the 85th's fixes for approved reveals (SECURITY):
  - High: roll apps' reveals kept neither the gate nor step-up. Both are asked now, and one approval covers an apps answer.
  - High: syncs, bound references, gateways, key hosts, shares and identity rules read as their maker and never met the gate. Each now needs a lasting-access approval bound to exactly that registration, and a look approval never pays for one.
  - Medium: an approval is used only by the credential that asked, the narrowest first. Turning the protection off asks a recent sign-in and mails approvers. A gated person can't promote out of a gated environment.
  - Low: an approval is spent last, a move's source is gated, regions forward gated entries home, covering rows are read once per call, and the dashboard offers "Ask to reveal".
  - roll apps' approval error is boxed: unboxed, it overflowed a deploy test's stack.
- #2898 (the 85th's M5): a rule can name one CA (`index: "ca:<id>"`, `write`) and sign under it while writing nothing. Identities take `sign_cas`, and the CLI takes `--sign-ca`.

Ranked next:
1. Multi-region phase 3 (the deny ledger) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.**
2. Done, in review (branch `secrets-acme-device-inventory`): device-only ACME accounts without an External Account Binding, so stock Apple devices enroll. A CA opts in (`device_attest.no_binding`); such an account orders one `permanent-identifier` an order, on the CA's device inventory (`…/acme/devices`, `roll secrets cas devices`, the ACME panel's Inventory), with a hardware attestation, rate-limited per account and per client address. Taking a device off revokes the certificates it got through the inventory. `device-attest-01` itself is #2911.
3. Read-your-writes across regions (S–M), and serving through a home outage (L, after phase 3).
4. EST through a trusted TLS-terminating proxy, then SCEP and CMP for Intune and Jamf fleets (L).
5. Lasting-access approvals in the dashboard: listing the registrations that read a gated environment as people, so an approver can review the ones made before the protection was turned on (S–M).
6. The eighty-sixth review (cold, read only): #2857 onward, with approved reveals end to end.

**State, 2026-12-16 02:30 CET.** The eighty-fourth review is done (#2789 to #2833, read together), and every finding from it is fixed on main (#2848). It found nothing high. Since #2821:
- #2829: EST bindings are one-time codes by default.
  - A batch of up to 1000 is made in one call, and delivered by the CLI (`--out`, 0600) or a dashboard download, never displayed.
  - Spent codes keep renewing their devices.
  - The CLI no longer prints passwords into a pipe.
- #2833: agent templates.
  - `--render TEMPLATE=OUT` repeats, up to 32 files from one read.
  - `{{ range . }}` over the folder's keys.
  - `--on-render COMMAND`: no shell, debounced, 30 s, never a value.
  - The injector takes `template.NAME`.
- #2848, the 84th's fixes:
  - Medium: a read region's forwarded hop now carries its body's digest under the MAC, and the home verifies the MAC before reading any body, so forged hops can't hold the body pool. Upgrade read regions before their home.
  - Low:
    - a region that merged under the previous key can't be retired right after a rotation;
    - retire checks roll-access's own spool;
    - `--on-render`'s child loses the identity-login variables, and the agent is non-dumpable on Linux;
    - the injector counts every file toward 32;
    - an optional policy refuses ephemeral containers that mount the token or target the agent.

Ranked next:
1. Multi-region phase 3 (the deny ledger) and a second region on roll.sh. These are **waiting on the operator's answers to multi-region.md §7**.
2. The agent keeps certificates on disk: issue from a project CA, write cert and key, and renew before expiry with `--on-render`, as Vault Agent's `pkiCert` and `step ca renew --daemon` do (M).
3. Injector init-only mode for jobs and batch pods: render once, no sidecar (S).
4. Templates over more than the agent's own folder, each folder checked as a read by the agent's identity (S–M).
5. Approval-gated reveals: a protected key's reveal waits on a second person, as Vault control groups do (M).
6. ACME `device-attest-01` for Apple and Android fleets (M); EST through a trusted TLS-terminating proxy, then SCEP and CMP (L).
7. Read-your-writes across regions (S–M), and serving through a home outage (L, after phase 3).
8. The eighty-fifth review (cold, read only): #2848 onward.

**State, 2026-12-15 18:30 CET.** The eighty-third review is done (#2713 to #2787, read together), and every finding from it is fixed on main. Step-up now covers writes, and key rotation waits for read regions' audit spools. Since #2788:
- #2789: the injector shares a group with a pod's containers only when the pod asks (`file-group`, or an explicit `containers` list). A container that already mounts one of the injector's volume names is refused.
- #2790: SPDX SBOMs for every release asset and image, built from the crates compiled into the shipped binary (`cargo auditable` plus syft) and attested. release-cli's actions are pinned, and tag builds no longer use the Rust cache.
- #2806: step-up for writes, decided for roll apps and MCP. In an environment that asks for step-up, every value change (set, delete, import, promote into, rollback, restore, applying a change request) needs a fresh session. So do opening a secret request and renaming the environment, which would otherwise route around it.
- #2812: rotation's `"all"` waits for every read region's spool to drain, and for its nodes to stop writing under the old key. A dead region is retired by the operator, and its unmerged batches are recorded as a gap.
- #2819, the 83rd's fixes, all for read regions (multi-region is off unless `ROLL_REGION` is set, and no deployment runs one):
  - High: a read region dropped token-abuse alerts (decoys, new networks, unusual requests). Those requests now go home.
  - Medium: an `ask` answered 500 (now forwarded home); deleting a node's newest spool batches left no gap (now a high-water mark, and values pause once merges lag 60 s); bodies were buffered before a hop was authenticated (headers checked first, streamed under a semaphore).
  - Low: one seal per batch, a physical-standby check at start, `/internal/` 404, counted drops, wider gap rows.

Gates: a `systemd-run --user` unit allows 1024 open files, and roll-access's tests fail there with "Too many open files". Every gate unit now runs with `LimitNOFILE=65536`. The earlier red roll-access runs on #2764 and #2787 were this.

Ranked next:
1. Multi-region phase 3 (the deny ledger) and a second region on roll.sh: **waiting on the operator's answers to multi-region.md §7.** They decide what runs, and what it costs, on AWS.
2. Serving reads through a home outage, and promoting a read region (L). This builds on phase 3.
3. Read-your-writes across regions: writes return `X-Roll-Seq`, and a region waits or forwards while behind (S–M).
4. Agent templates: a command or signal after each render, several template/output pairs, `range` over a folder's keys (M).
5. EST: one-time enrolment codes by default, and mTLS proof through a trusted TLS-terminating proxy (M); then SCEP and CMP for Intune and Jamf fleets (L).
6. The eighty-fourth review (cold, read only): #2789 to #2819.

**State, 2026-12-15 08:00 CET.** Every finding of the eighty-second review is fixed on main, the read-then-write-back race in key rotation is closed for every product, and multi-region phases 1 and 2 are built (off unless `ROLL_REGION` is set). Since #2707:
- #2709 and #2713, the 82nd's fixes:
  - **High:** step-up now asks for a recent sign-in when someone makes, edits or forces anything that later reveals at their rights (syncs, `bind_ref`, placeholders, exports, gateways; `Caller::need_registration`).
  - **EST:** each certificate renews once and the renewal revokes it (superseded); reenrolls are rate-limited; revoked certificates no longer count toward `CSR_MAX`.
  - **Fallback files** keep each dynamic credential's lease end and stop serving it after.
  - **Release workflows** check out the tag itself and verify its commit; `latest` moves only for the latest release; actions and base images are pinned.
  - **The injector's RBAC** is fenced by a ValidatingAdmissionPolicy (Kubernetes 1.30+).
- #2700: the agent's `/health` is `degraded`, not down, while it answers from its fallback during an outage.
- #2712, #2735: key rotation could lose a value a request read before the sweep and wrote back after.
  - Every product's `"all"` now needs a clean confirming pass.
  - `Resealer::fresh` reseals bytes kept past a request.
  - roll code's webhook and review-app updates write only what the patch set.
  - roll search (#2693) and roll previews (#2714) fixed their own paths.
- #2743, #2787: multi-region phases 1 and 2.
  - A read region serves metadata and, within 5 s of the home, values from a read-only replica; everything else is forwarded and re-authenticated at the home.
  - Every read there is audited through a MACed spool before it's answered, and merged onto each project's one chain (v3, naming the region).
  - A revoked token stops reading values in a read region about 7 s after the revocation.
- #2764: EST same-key renewal. The CSR's signature proves the old key; it is the default for new bindings.
- #2778: the injector serves pods whose containers run as different users through a shared group (`--file-group`, 0640), and the agent renders `--write` templates (`{{ .KEY | json }}`, the agent's own folder only).

In flight: the eighty-third review (cold, read only: #2713 to #2787), and key rotation waiting for read regions' audit spools to drain before `"all"` (until then the docs say to check each region's last merge).

Ranked next:
1. The eighty-third review's findings.
2. Rotation's `"all"` waits for spools to drain (in flight).
3. Multi-region phase 3, the deny ledger, and a second region on roll.sh: **the operator's answers to multi-region.md §7 come first** (they decide what runs, and pays, on AWS).
4. CLI step-up (S): confirm it's you from the terminal, not only the dashboard.
5. SBOMs for the release images (S); pin release-cli.yml's own actions and drop rust-cache on tag builds (S).
6. SCEP and CMP beside EST, for Intune and Jamf fleets (L).

**State, 2026-12-14 04:30 CET.** Everything the 81st review ranked has landed, and key rotation is closed out: every product reseals after a deployment-key rotation (#2681). The eighty-second review is done (#2667 to #2704, read together), and its fixes are in flight. Since #2669:
- #2673, step-up: a protected environment can ask a person's session for a recent sign-in (sudo mode's two hours) before its riskiest calls. `roll_auth::SignedIn` gained `fresh_until` (every thread told). Tokens aren't asked when used; they're checked when they're made or widened.
- #2681: "Key rotation" closed out. roll-access (#2678), roll previews (#2590) and the edge's ACME account key (#2576) reseal too, so the previous key goes once every product says "all".
- #2682: a Kubernetes injector (`operator inject`). Pods opt in with a label, and a webhook adds the agent as a native sidecar, logged in as the pod's own service account. The agent gained `--write` (a folder as a 0600 file) and `--health` (an exec probe).
- #2685: release-images.yml, called from release-cli on a `cli-v*` tag, publishes `ghcr.io/roll-sh/roll` (built from the release's own binaries), the operator's and the CSI provider's images. Nothing is published until the first tag (it should be `cli-v0.1.0`), and the GHCR packages must be made public once.
- #2700: the agent's `/health` is 200 `degraded` while it answers everything it serves from memory or the fallback during an outage, and 503 `refused` once roll refuses. One check runs at a time, reused for up to 5 s while nothing moved, so the tokenless endpoint can't drive roll reads.
- #2704: EST (RFC 7030) on project CAs. Enrolment bindings (id plus password, names, end, uses) are looked up on every request, and the right password works through the wrong-password lock.
- #2706: [multi-region design](secrets/multi-region.md). One home per deployment, read regions on a physical replica, a three-region deny ledger for a 10 s revocation bound, and one audit chain. Seven phases; its §7 has the operator's open questions.

The 82nd review's findings, all fixes in flight:
- High: step-up was bypassed by registrations that later reveal at their maker's rights (syncs, `bind_ref`, placeholders, gateways), so a stale session could send production's values out with a webhook sync.
- Medium: EST's reenroll had no limit, and `CSR_MAX` counted revoked certificates, so one leaked device password could block a CA's issuing for 30 days.
- Medium: release-images checked out its tag by bare name, so a branch of the same name would win.
- Low: a dispatch could move `latest` backwards; the release's actions and base images weren't pinned; the injector's RBAC allows patching its whole webhook (a policy will fence it to `caBundle`); the agent's fallback file kept dynamic credentials past their leases.

Ranked next:
1. Land the 82nd review's fixes.
2. Multi-region phases 1 and 2: a read region on a read-only replica that forwards writes, then reveals in the region through the audit spool. Neither needs new infrastructure: `nodes.rs` tests them on a frozen replica. Phase 3 (the deny ledger) and roll.sh's second region wait on the operator's answers in §7.
3. EST proof of possession on reenroll: a "same key only" binding option, or a request signed with the old key, as EJBCA and step-ca require (M).
4. The injector for containers running as different users, sharing through `fsGroup` as Vault's injector does (M); templates for `--write` (M).
5. CLI step-up (S) and SBOMs for the images (S).
6. SCEP and CMP beside EST, for Intune and Jamf fleets (L).
7. The eighty-third review (cold, read only): the 82nd's fixes and multi-region phase 1.

**State, 2026-12-13 19:00 CET.** The eighty-first review is done: a product review against Doppler, Infisical, Vault, AWS Secrets Manager, 1Password, GitHub environments, Vercel and Railway. Its bug and its two first-run gaps are fixed, and both fixes are landing. roll search's credentials took `roll_crypto::random` (#2654), so nothing is left outside the module from the 80th's list. Since #2642:
- #2667, the 81st's bug: once `roll login` had run, `--fallback` sealed its file under the access token, and a refresh then left the file unopenable, so the fallback was gone when an outage came.
  - A login keeps a fallback key of its own (32 random bytes, in the 0600 `logins.json`). Files are keyed by `ROLL_FALLBACK_KEY`, else the login's key, else the token.
  - `roll secrets setup --fallback` remembers the file, and `roll run --no-fallback` skips it for one run.
  - `roll secrets agent --fallback FILE` answers through an outage from memory, then from its file after a restart.
- #2668, the 81st's first-run gaps: `rolld --eval DIR` replaces the five-line local trial. It makes the directory with its own key and token, runs roll secrets and access on loopback alone, and prints the `export` line. The guide's start names roll.sh (by invite) beside running one's own.

In flight: step-up reauthentication for sensitive reveals (the 81st's next gap; Vault's control groups and 1Password's re-prompt are the comparison).

Ranked next:
1. Land step-up reauthentication.
2. A Kubernetes injector: a mutating webhook that adds the agent beside a pod, as Vault Agent Injector and Infisical's do. The operator and the CSI provider cover synced Secrets and mounted files, but not a sidecar that renews leases and keeps values out of etcd. Size M–L.
3. EST (RFC 7030) for the private CA, so devices and routers enrol without the CLI. Size M; CMPv2 only if someone asks.
4. Done: "Key rotation" closed out. roll-access reseals (#2678), the edge's ACME account key does (#2576) and previews' does (#2590), so once every product says "all" the previous key goes.
5. Multi-region: a read replica per region with writes to one home, as Doppler and AWS Secrets Manager replicate. Size L; design first.
6. The eighty-second review (cold, read only): #2667, #2668 and step-up read together.

**State, 2026-12-13 13:00 CET.** The eightieth review is done (#2582 and #2604 read together), and every finding from it is fixed on main (#2640). Next item 4 is done (#2609). Roll search's reseal (#2583) and roll previews' (#2590) have landed on the heartbeat. Since #2605:
- #2609: health reports `ca_key_unopened` when a CA's older key doesn't open. It names the key and says to renew the CA with a new key (#2575 kept such a CA signing, but only logged it).
- #2640, the 80th's fixes:
  - Medium: every credential the review found now takes `roll_crypto::random`, the module's DRBG in a FIPS build: Postgres role passwords, S3's target-sealing and API keys, the MCP gateway's hook secrets, Redis `GENPASS`, queue salts, the CLI's fallback salt and the model gateway's OAuth. The scan covers those crates whole, tests included, so a new test can't bring `getrandom` back. Only search-es's credentials remain (told roll search).
  - Medium: an orphan branch's push check reads its whole tree, so a later clean push no longer hides a value.
  - Low:
    - apps' and code's rotation tests prove a non-rotating node beats and holds back "all";
    - one wait/restart helper (`roll_keyring::reseal::again`) serves both the database sweep and the Fargate pass;
    - accounts' `invalid_grant` clear is reseal-safe;
    - the "too far" message is neutral.

In flight: the eighty-first review, a product review against Doppler, Infisical, Vault, AWS Secrets Manager, 1Password, GitHub environments, Vercel and Railway. Phase B is in the other threads (MCP/access sinks and upstreams, the edge's ACME keys).

Ranked next:
1. The eighty-first review's findings, ranked when it reports.
2. "Key rotation" close-out once MCP/access and the edge reseal too: every product's status says "all" with this build on every node, then the previous key goes.

**State, 2026-12-13 07:00 CET.** The seventy-ninth review is done (#2521, #2529, #2534, #2535, #2545, #2561 and #2575 read together, plus what a FIPS build left outside the module), and every finding from it is fixed on main (#2604). Every product roll secrets owns reseals after a deployment-key rotation. Since #2537:
- #2545: a flow test for `roll run --watch` after a refused renewal (409): it reads its folder again and restarts with the new credential (the 78th's last finding).
- #2561: roll accounts (TOTP seeds, SSO secrets and grants) and roll code (reviewer and provider keys, webhook and review-app secrets, chat tokens, GitHub and host tokens, automations, Linear, sandboxes) reseal under the new key, through one shared sweep (`roll_keyring::reseal`, roll apps' moved out). Each reports `reseal` to admins in `GET /v1/accounts` and `GET /v1/code`.
- #2575: a CA whose older key doesn't open still signs with its current one. That key's leaves get a 503 for their CRL, never one signed by another key.
- #2582: Fargate sandboxes' start specs in S3 are resealed too, written back only while still the object read (`If-Match`). It's part of roll code's `reseal`.
- #2604, the 79th's fixes:
  - High: a reseal said `"all"` while a node still on the old key could seal (a rolling restart, ECS's `MinimumHealthyPercent 100`, blue/green). Every node now runs `roll_keyring::reseal::Heartbeat` naming its key. "all" needs a finished pass that began after the newest other-key heartbeat plus 5 minutes. `Sweep::page` refuses to run without a heartbeat. Deploy this build on every node before rotating.
  - High: past the 5,000-commit merge-base cap, review rules saw a partial path list. `MergeBase { At, Unrelated, TooFar }`: too far means unknown paths, no auto-approve and a `paths_unknown` blocker.
  - Medium: FIPS randomness for roll-auth's grant secrets, roll-access, S3's STS keys and nonces, access keys and SSE salts, accounts, code, packages and previews. What still uses the system's randomness is listed in "A FIPS build".
  - Low: an SSO grant renewal and a TOTP confirm survive a reseal of their row. An orphan branch's push check reads that push's commits and passes when they're clean.

In flight: nothing of roll secrets'. The other products adopting the sweep are other threads' (roll search #2583, roll previews #2590, roll MCP's sinks and upstream credentials, the edge's ACME keys).

Ranked next:
1. When the other products' reseals land, say so in "Key rotation": once every product's status says "all", with this build on every node, the previous key goes and nothing is kept for good. Check each one starts a `Heartbeat`.
2. The eightieth review (cold, read only): #2582 and #2604 read together (the heartbeat and "live" rule, the merge-base enum and its blockers, the conditional S3 write), plus the other threads' sweeps as they land.
3. What a FIPS build still leaves outside the module: search's credentials (`rand::random`) and the model gateway's OAuth state and PKCE values onto `roll_crypto::random`, each with its own thread's gate.
4. A health finding for a CA whose older key doesn't open (#2575 logs it; health doesn't show it yet).

**State, 2026-12-12 14:00 CET.** FIPS steps 2a and 2b have landed (#2290, #2238). The seventy-eighth review is done (FIPS 2a and 2b, #2194, #2196, #2219 and #2224, read together), and every finding but one test is fixed on main (#2534). roll's push check has a real merge base (#2535). Since #2251:
- #2238, FIPS step 2b: a FIPS-approved sealed box (`roll-seal-v2-p256`: ECDH P-256, HKDF-SHA256, AES-256-GCM) in the server, `roll`, all six clients and agents' endpoint keys, with one test vector that every client opens.
- #2290, FIPS step 2a: `crates/roll-crypto` gives every product its primitives (SHA-2, HMAC, HKDF, PBKDF2, AES-GCM, ECDSA, Ed25519, RSA, JWT). In an ordinary build they are the crates roll always used, byte for byte; in a FIPS build they are aws-lc's module. MD5 and SHA-1 go only through `roll_crypto::legacy`, naming the use. A FIPS build hashes new passwords with PBKDF2-HMAC-SHA256 at 600k iterations and rehashes argon2 at sign-in.
  - Landing it took seven merges of main. Other threads kept adding direct `sha2` and `hmac` calls: previews' flows, the gateway's keys, and Postgres' SCRAM verifier, which had moved to pg-control.
  - The merge queue squashed it onto a newer main that the gate hadn't seen. roll apps' review 21 had added a `decrypt` call in between, so apps-control stopped compiling. #2521 fixed that within the hour.
- #2529: since roll apps' review 21, making an environment ran the `docker` CLI, so rolld's secrets tests (no Docker, empty `PATH`) failed. A machine without `docker` now holds no volume.
- #2534, the 78th review's fixes:
  - Medium: a TOTP key's lock and last accepted code follow its seed's fingerprint, not its version. A comment edit had reset both for a writer guessing codes.
  - Medium: `roll secrets edit` on Windows closes its temporary file before the editor opens it. Every edit had failed.
  - Randomness: everything roll secrets makes takes `roll_crypto::random`, which is the module's DRBG in a FIPS build, and a test fails on any other source.
  - Low:
    - a change request checks `if_seq`;
    - a planned promotion checks the target as well as the source, again inside its write;
    - `ca_public_domain` in health names CAs made for a public domain before the rule;
    - roll apps' password rehash race no longer loses a sign-in;
    - the MD5/SHA-1 scan reads every dependency table.
- #2535: roll's own push check, and every place a change's paths are read (reviews, CODEOWNERS, CI, the AI reviewer), took the merge base from a first-parent walk. A branch that had merged main walked back to where it was first cut, so it read weeks of main as its own. Its check failed with "past 20000 candidates", or as adding a value that main held. The merge base is now the newest commit the branch shares with main. A branch sharing none within 5,000 commits is named as unread.

In flight: nothing of roll secrets'.

Ranked next:
1. A flow test for a watch after a refused renewal (the 78th's sixth finding). `roll run --watch` gets a renewal answered with 400 or 409, then reads its folder again and restarts with the new credential. This is how a GitHub App token is replaced before it ends.
2. Rewriting other products' sealed data after a deployment-key rotation: TOTP and SSO seeds in roll accounts, and roll code's reviewer keys. roll apps' reseal sweep has landed and is the pattern to follow.
3. A CA skipping an older key that fails to open (the 76th's suggestion beside bug 2).
4. The seventy-ninth review (cold, read only): #2521, #2529, #2534 and #2535 read together, plus anything a FIPS build still leaves outside the module. Start with the reach of `getrandom` outside roll secrets.

**State, 2026-12-10 00:25 CET.** The seventy-seventh review (outside link providers, CA and ACME issuing, the CLI's other commands) is done, and every finding from it is fixed on main. FIPS's four open questions are decided (the user's word of 12-09: choose what's best, and report). Since #2211:
- #2219, data loss (the 77th's bug 1): `roll secrets edit` leaves out keys it couldn't read (sensitive, or writable but not revealable), names them in the file's header, and sends only what changed, never a whole-folder replace; a replacing import keeps keys the caller can't reveal (`kept`), which protects older CLIs. `backup --out` won't overwrite without `--force` or a yes; `edit`'s temporary file on Windows gets the user's own access list.
- #2224 (the 77th's bug 2 and the rest): deleting a public certificate with a held leak revocation is refused (409 `in_use`, send it first); `promote`'s rows carry a `source_stamp` and the apply answers 409 `stale` if the source moved; Kubernetes clusters, GitHub Apps, Snowflake, Atlas and directories replace their credential (checked first, the replacer becomes the maker); private TLS CAs refuse public suffixes, as SSH CAs do; rolld keeps one Kubernetes client per cluster CA.
- FIPS, decided: MD5 and SHA-1 only for protocol uses that protect nothing (S3's ETags and `Content-MD5`, git ids, Redis scripts, Painless); new passwords hashed with PBKDF2-HMAC-SHA256 in a FIPS build, argon2 still verified and rehashed at sign-in; Ed25519 kept (FIPS 186-5); a P-256 sealed box in the server and all six clients in one step.

In flight: FIPS step 2a (the decisions recorded, passwords, the MD5/SHA-1 boundary, the remaining primitives onto the module) and step 2b (the P-256 sealed box everywhere, agents' endpoint keys too).

Ranked next:
1. Land FIPS steps 2a and 2b.
2. The seventy-eighth review (cold, read only): what landed since #2194 read together (#2194, #2196, #2219, #2224 and both FIPS steps), plus anything those steps left.
3. Rewriting other products' sealed data after a deployment-key rotation: roll apps' reseal sweep is on its list; the rest (TOTP and SSO seeds, reviewer keys) after FIPS 2a, which touches the same accounts code.
4. A CA skipping an older key that fails to open (the 76th's suggestion beside bug 2).

**State, 2026-12-09 13:40 CET.** The seventy-sixth review (this week's landings read together; identities, the issuer, placeholders and TOTP) is done, and every finding from it is fixed on main (#2194, #2196). Since #2182:
- #2194, security (the 76th's bug 2, high, and the follow-ups):
  - a renewed CA's older key (`ca_previous`) is re-encrypted by a data-key rotation and carried in backups while its certificate lasts; the sealed-column guard now checks columns, not files;
  - every branch push is scanned for roll's tokens, including repos no secrets project stands for (they were never revoked there);
  - registrations made as `operator` show in Health (`operator_made`) and a standing admin who is a person can adopt them (`POST …/adopt`);
  - a GitHub or GitLab identity accepting any ref warns (`identity_any_ref`);
  - .NET takes a caller's handler (`RollSecretsOptions.Handler`, redirects still off);
  - the folders answer adds `can_environment` and `can_project`; "Create sync" waits for a folder the caller may sync.
- #2196, security (the 76th's bugs 1 and 3–7):
  - editing a sync that pushes values needs `reveal`, and the editor becomes its maker (it had pushed at the original maker's rights to the editor's target);
  - re-encryption takes turns per project with a share of each sweep, and a project that gets nowhere backs off and shows as `stuck` / `rekey_stuck`;
  - a renewal refused with 400 or 409 makes every watch read its folder again for a fresh credential;
  - placeholders revoke by id at any count; checking a TOTP code needs `write` where the seed is set, and a new seed resets its lock; a failing scheduled transit rotation backs off and shows as `rotation_failing`.

In flight: nothing of roll secrets'. FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. The seventy-seventh review (cold, read only). Candidates with no cold read lately: links' providers for outside platforms (the cloud and SaaS rotators, AWS roles, Kubernetes clusters), CA and ACME issuing end to end, and the CLI's non-run commands (`import`, `edit`, `promote`, `diff`).
2. Rewriting other products' sealed data after a deployment-key rotation: roll apps' reseal sweep is on its list; the rest (TOTP and SSO seeds, reviewer keys) after it.
3. A CA skipping an older key that fails to open (the 76th's suggestion beside bug 2).
4. FIPS past step 1, once the user decides.

**State, 2026-12-09 08:05 CET.** The seventy-fifth review (the dashboard, syncs and rolld's link providers) is done, and every finding from it is fixed on main. So are the 65th's last gaps. Landed since #2139, each with main's CI green:
- #2138 (the 73rd's §3.1): a project's data key rotates (`POST …/kms/rotate-data-key`, `roll secrets kms rotate-data-key`). A ring per project; each value names its key; the sweeper re-encrypts in passes of up to 20,000 rows, resumable on any node; the older key is destroyed once nothing uses it (audited). It doesn't make a purge final against copies taken before it: docs/secrets.md "Purge" says what does (the deployment key's rotation, or a customer key's deletion).
- #2158 (the 74th's gaps 1 and 2): `lease_ends` in every answer that issues a dynamic credential; renewal at two thirds of the life left with backoff (one schedule, a shared fixture) in `roll run --watch`, `render --watch`, the six clients and the Lambda extension; opt-in `revokeOnStop` in the clients.
- #2147, security (the 75th's §1.2 and §3): a 404 counts as revoked only when the product sent it, so a lease on a product that's off stays to retry (`revoke_failing`); a revealed value is read out to screen readers; the folders answer carries `can`, and the pages offer only what the caller may do; lists mount 200 rows at a time (first row at 5,000 keys: 9.2 to 1.4 s).
- #2171, security (the 75th's §1.1, high, and §2): a sync's credentials are the folder's own keys only, pinned when someone who may make the sync makes, edits or resumes it; a newer version counts only from a writer who could make the sync, anything else pauses the sync (`sync_stopped`). Marks name the sync; one name that isn't roll's is skipped, not fatal; backoff to 6 h and a pause after 24 h of failing; a push renews its hold; `…/run` queues (202); `PUT …/syncs/{id}` edits a sync under its id.
- #2175 (the 65th's gaps): transit `rsa-2048/3072/4096` and `ecdsa-p256` keys (sign and verify with Vault's options, RSA-OAEP, public keys as SPKI, PEM and JWK), `auto_rotate_period` (the sweeper rotates when due, audited), and `POST …/cas/{id}/renew` (same key, or a new key cross-signed both ways). On aws-lc-rs, so a FIPS build keeps every type.
- From the other threads: roll apps' #2141 (shell and loader names in its build-argument list), #2152 (`<home>/apps/key` still opens what it sealed once a deployment key is given) and #2172 (apps' never-resealed data is named under "Key rotation"; keep `_PREVIOUS` while apps holds older deployments).

In flight: nothing of roll secrets'. FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. The seventy-sixth review (cold, read only). Candidates with no cold read lately: what landed in the last two days as a whole (#2138, #2158, #2171, #2175: data-key rotation, lease renewal, sync credentials, transit's new key types and CA renewal); workload identities and the issuer; placeholders and TOTP.
2. Follow-ups:
   - other registrations made as `operator`;
   - GitHub App pushes to repos not linked to a secrets project;
   - a Health warning for loose GitHub identities;
   - .NET's handler;
   - "New sync" offered before a folder is chosen, and buttons a subfolder-only caller still sees (#2147's gaps);
   - a backup carrying a renewed CA's older key (#2175's limitation).
3. Rewriting other products' sealed data after a deployment-key rotation: roll apps' reseal sweep is on its list; the rest (TOTP and SSO seeds, reviewer keys) after it.
4. FIPS past step 1, once the user decides.

**State, 2026-12-07 14:05 CET.** The seventy-fourth review (the runtime surfaces) is done, and every finding from it is fixed on main. Landed since #2116, each with main's CI green:
- #2121, security (the 74th's client and integration items):
  - the CSI provider's strict read and the GitHub Action follow no redirect;
  - the operator, the Action (unless `dynamic: true`) and `data.roll_secrets_values` leave dynamic keys out and name them;
  - all six clients' watches retry a change that didn't resolve;
  - the TypeScript client has a request timeout;
  - Go logins can opt in to plain http;
  - .NET's `ToString` prints counts;
  - a box's `v` is compared as an integer;
  - Python and Ruby keep one connection per client (TLS reads: 3.7 to 0.49 ms in Python, 6.8 to 0.31 ms in Ruby, on loopback).
- #2135, security (the 74th's CLI items):
  - every client the CLI builds follows no redirect (a unit test fails on any other constructor);
  - `roll.toml` entries with control or bidi characters are ignored and everything printed from it is escaped;
  - `roll ssh` removes its key on SIGINT, SIGTERM and SIGHUP (and Windows console events);
  - the steering list gains `PS0`, zsh's prompts, `GLIBC_TUNABLES`, `FCEDIT` and `KUBECTL_EXTERNAL_DIFF`, matched in any case;
  - `roll run` warns of leases nothing renews, `--watch` revokes replaced and last leases (`--keep-leases`);
  - inherited `roll://` variables resolve;
  - the CLI's references parse with the shared exact rule.
- From the other threads: roll apps adds the same shell and loader names to its build-argument list (`steers_a_process`), keeping its own list.

In flight: rotating a project's data key (the 73rd's §3.1; its work is backed up on `wip/secrets-rotate-data-key`). FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. Land data-key rotation.
2. Lease expiry in the values answer (the 74th's gap 1): `lease_ends` per lease, renewal at two thirds of the remaining life with backoff, in `roll run --watch`, the six clients and the Lambda extension (one round trip less per lease at a cold start); and revoking on stop in the clients' watches (gap 2, opt-in `revokeOnStop`).
3. The seventy-fifth review (cold, read only). Candidates with no cold read lately: the dashboard's secrets pages since #2034; syncs and their platforms; links' providers in rolld.
4. Rewriting other products' sealed data after a deployment-key rotation (apps variables, TOTP and SSO seeds, reviewer keys), so `_PREVIOUS` can go once roll secrets says `resealed: all`.
5. Follow-ups:
   - other registrations made as `operator`;
   - GitHub App pushes to repos not linked to a secrets project;
   - a Health warning for loose GitHub identities;
   - .NET's handler.
6. The 65th's remaining gaps:
   - transit RSA and ECDSA P-256 keys and `auto_rotate_period`;
   - renewing a root CA.
7. FIPS past step 1, once the user decides.

**State, 2026-12-07 08:50 CET.** The seventy-third review is done, and every finding from it is fixed on main. Landed since #2072, each with main's CI green:
- #2080 (the 69th's §11): Home's Health is kept per project until its change number or audit head moves (at most 60 s), filtered for each caller after the cache; `missing` takes one view per (environment, folder); reads no longer make notification subscriptions due (`audit_heads.event_seq`); a sink waits out `Retry-After` (capped at the backoff's hour). The operator's Home on 200 fake projects: 1.23 s every load before, 7.9 ms after the first.
- #2087: `Secrets::delete_keys_as_maker`, named keys out of a folder as their stored maker may now, for roll apps' moved services (#2097 uses it).
- #2091, security (the 73rd's store items):
  - a request's sealed values go once it's applied, closed or stale, and purge and retention reach rejected ones, so a purged value can't be read through the request that wrote it;
  - a start whose key opens nothing serves 503 `wrong_key` and mints nothing; `append` never nulls a head a key it lacks MACed; a project's head is made with it, so a deleted log reads as `head`;
  - the `PUT …/kms` probe takes only a denial as proof of the pin;
  - a restore's writes go in under `production_approvals`;
  - the sweeper reseals every data key (500 a pass);
  - `Unwrapper` asks KMS once per miss (single flight);
  - `ROLL_SECRETS_AUDIT_REQUIRED` refuses reads whose audit row can't commit; docs say database copies of purged values stay readable until the deployment key goes;
  - Health counts by `projects.kek_id`, opening and writing nothing; `GET …/audit?key=` reads a side table.
- #2115, security (the 73rd's §1.1, high): the deployment key is resolved once (plain, wrapped or sealed) and every product gets it as a `roll_keyring::Keyring` (current, previous, next); `ROLL_SECRET_KEY_NEXT` for a rolling fleet rotation; no setting is silently ignored; AWS KMS calls time out after 10 s. A key a KMS can't unwrap now refuses the start (it used to leave roll secrets at 503 and every other product keyless).
- From the other threads: roll apps' #2085 and #2097 (a transfer deletes the old project's link keys as whoever offered it, through `delete_keys_as_maker`, only the folder's own link keys).

In flight: the seventy-fourth review (cold, read only). FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. The seventy-fourth review (cold, read only): the runtime surfaces nobody has read cold lately: `roll run` and `roll run --watch`, the six clients' resolve and sealed paths, the GitHub Action, the Lambda extension, the CSI provider and the Kubernetes operator, against the server as it is now.
2. Fix what it finds.
3. Rotating a project's data key (the 73rd's §3.1): re-encrypt each current version in batches and drop the old key, so a purge is final against database copies.
4. Rewriting other products' sealed data after a deployment-key rotation (apps variables, TOTP and SSO seeds, reviewer keys), so `_PREVIOUS` can go once roll secrets says `resealed: all`.
5. Follow-ups:
   - other registrations made as `operator`;
   - GitHub App pushes to repos not linked to a secrets project;
   - a Health warning for loose GitHub identities;
   - .NET's handler.
6. The 65th's remaining gaps:
   - transit RSA and ECDSA P-256 keys and `auto_rotate_period`;
   - renewing a root CA.
7. FIPS past step 1, once the user decides.

**State, 2026-12-06 16:40 CET (after #2028's entry).** The seventieth, seventy-first and seventy-second reviews are done, and every finding from them is fixed on main. Landed since #2028, each with main's CI green:
- #2034 (the 71st's dashboard items): change-request links open any request, the clipboard clear survives switching windows, Escape closes History.
- #2036, security (the 70th's link and lease items):
  - linking a resource asks the caller's rights on it, and its maker is re-checked at every use;
  - Postgres permissions parse strictly and AWS IAM users are exclusive;
  - leases on deleted Postgres branches end;
  - a demotion revokes dynamic credentials.
- #2046, security (the 71st's server items): imports onto protected environments are a standing admin's and follow their maker; a reopened request asks every approver again; environment deletes respect folder policies; approver mail goes only to people who may read.
- #2056: rolld's bucket link test answers the key list that #2036's revoke reads first (main's `rolld --bin rolld` was red).
- #2070, security (the 72nd's §1, §2.1, §5.2 and leftovers):
  - sharing a protected folder with another project is a standing admin's (`decides_for_others`); unsharing stays any admin's, a token's too;
  - protecting or renaming an environment revokes leases whose holder can no longer reveal them (`revoke_unreaching_leases`);
  - a request whose author may no longer make every change in it is `stale` at apply;
  - offboarding reads only the person's own rows, tokens and identities (roll-auth's `try_grants_of`);
  - a live link whose writer lapsed shows `lapsed` in the digest;
  - an approver list naming nobody who could approve is refused;
  - reviewing a request needs a session.
- #2071 (the 72nd's §2.2-2.4 and §5.1):
  - shares, secret requests and leases made through any of a person's sessions or tokens are theirs (`Caller::person_behind`), across `roll login` and `roll logout`;
  - find reads only the caller's projects, by a `(project_id, key)` range, keyset-paged, case-sensitive everywhere, 30 a minute per caller, and answers `{places, truncated}` (1836 ms to 0.47 ms on 200k fake rows in SQLite);
  - three roll MCP descriptions say what each call does and who may make it.

In flight: the seventy-third review (cold, read only). FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. The seventy-third review (cold, read only): the key hierarchy and crypto (data keys, `ROLL_SECRET_KEY` rotation, every KMS wrapper, backups); the audit log's chain, digests and completeness; versions, retention, purge, recovery and promote across environments; background work on several nodes.
2. Fix what it finds.
3. Follow-ups:
   - honouring `Retry-After` for sinks;
   - Health and Home caching (69th §11);
   - other registrations made as `operator`;
   - GitHub App pushes to repos not linked to a secrets project;
   - a Health warning for loose GitHub identities;
   - .NET's handler.
4. The 65th's remaining gaps:
   - transit RSA and ECDSA P-256 keys and `auto_rotate_period`;
   - renewing a root CA.
5. FIPS past step 1, once the user decides.

**State, 2026-12-06 16:45.** The sixty-ninth review is done, and every finding from it is fixed on main. So is roll apps' review 17. The seventieth review's import and resolve findings are fixed; its link and lease findings are in flight. Landed since 01:45, each with main's CI green:
- #1990 (the 69th's CLI items):
  - every secret the CLI reads at a terminal is read without echo (`read_secret`), with Windows prompts and leftover pasted lines discarded on Unix;
  - `purge` and shortening `retention` ask for the name, or `--yes`;
  - the Kubernetes dialog's token clears from the clipboard;
  - `edit` starts vim and emacs without swap or backup files.
- #2006, security (the 69th's server items):
  - Health flags audit sinks made as `operator` before #1511 (their maker can't be known), and a deleted or paused sink first takes every row up to its own `sink.delete`/`sink.pause`;
  - `unread` counts reads through imports, shared folders, bases and references (a recorded `last_read`, no audit-log scan);
  - `rotation_failing` clears when the key's value or link changes;
  - sinks drain oldest-first on four tasks of their own, back off, show `sink_failing`, and can be tested, paused and resumed;
  - an environment filter on notifications follows a rename.
- #2011, security (roll apps' review 17 §1): a key or folder delete can end its credentials at once (`retire_now`), a previous version in its grace too, unless another remaining key still holds them. Roll apps' purge, unlink and service delete use it (#2016).
- #2026 (the 70th's §3 and §11):
  - `.env` and JSON imports and diffs dedup in linear time on a blocking thread (8.6 s at 50k keys before, 0.2 s at 200k now);
  - a resolve asks each linked product once for all its fields;
  - a value references at most 64 folders.
- From the other threads:
  - roll apps' #2002 (one intercept leaf per wildcard binding, an LRU of 256, made after a connection's slot) and #1981 (the `Interceptor`);
  - #2016 (`retire_now` on unlink, service delete and removed prefix names);
  - #2020 (a person's same-environment `roll://` reference bound to its maker with `bind_ref_runtime`/`bind_ref` and read with `resolve_as`; old makerless ones bound to the recorded writer, or refused after 14 days).

In flight: the seventieth review's link and lease items. A link asks the caller's rights on the resource and re-checks its maker. A Postgres permission is parsed strictly, AWS IAM users are exclusive, leases on deleted branches end, a demotion revokes dynamic credentials, and roll apps checks for a dynamic key before issuing. FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. Land the 70th's link and lease fixes.
2. The seventy-first review (cold, read only). Candidates with no cold read lately:
   - the change-request and approvals flow end to end since #1902 and #1920;
   - the elevation flow since #1927 and #1936;
   - the dashboard's secrets pages since #2006.
3. Follow-ups:
   - Escape doesn't close the History drawer;
   - Health and Home caching (69th §11);
   - honouring `Retry-After` for sinks;
   - other registrations made as `operator`;
   - GitHub App pushes to repos not linked to a secrets project;
   - a Health warning for loose GitHub identities;
   - .NET's handler.
4. The 65th's remaining gaps:
   - transit RSA and ECDSA P-256 keys and `auto_rotate_period`;
   - renewing a root CA.
5. FIPS past step 1, once the user decides.

**State, 2026-12-06 01:45.** The sixty-eighth review is done. Every finding of roll secrets' own is fixed on main, including its high one. Roll apps' egress finding is fixed in roll-intercept by #1981, which roll apps is landing. Landed since 19:45, each with main's CI green:
- #1961, security (the 68th's items 2, 5 and 12):
  - Terraform marks `roll_secrets_sync.target`, MCP upstream and hook URLs and audit sink URLs sensitive;
  - the provider never follows a redirect;
  - the operator chart has a namespaced mode (`watchNamespaces`, `ROLL_WATCH_NAMESPACES`), with cluster-wide still the default.
- #1969, security (the 68th's items 1, 4 and 6-11):
  - a deleted sync's made names are kept for 30 days and adopted by a new sync in the same project, environment, folder and exact target, so a sync made again (a restore, a Terraform replace) keeps updating CI;
  - every token sync kind leaves a variable roll didn't make alone (one helper, plus a one-time migration counting what each sync had pushed);
  - names that fold together on case-insensitive platforms are refused;
  - names are checked against each platform's rules, and Key Vault and Google names are encoded;
  - GitHub org syncs re-set repository lists only when they change;
  - `notify` syncs resolve nothing;
  - losing admin closes a gateway link at once;
  - Health names a key tagged sensitive after it was synced.
- #1976 (roll apps' #1958 review): an issued link credential is shared only within one folder, so two services linking one resource get their own keys. Resources that can hold only one credential per project still share. Already-shared credentials split at each folder's next rotation.
- From the other threads:
  - roll apps' #1958 (managed links in `/services/<id>`) and #1967 (a tunnel cap);
  - #1981 (roll-intercept's `Interceptor`: one per network, owning the 16-connection cap, the leaf cache and the upstream config, with a 10 s connect timeout) is landing through roll apps.

In flight: nothing of roll secrets'. FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. The sixty-ninth review (cold, read only). Candidates with no cold read lately:
   - the CLI's `roll secrets` commands beyond `run` (import/export, envs, shares, requests);
   - the dashboard's members and access pages for secrets;
   - Health and its findings (`health.rs`, `insights.rs`);
   - the event and notification sinks (`sinks.rs`, `events.rs`, `notifications.rs`).
2. Follow-ups:
   - GitHub App pushes to repos not linked to a secrets project aren't scanned (code-control);
   - a Health warning for GitHub identities that name neither `event_name` nor `job_workflow_ref`;
   - .NET: take a handler instead of an `HttpClient`.
3. The 65th's remaining gaps:
   - transit RSA and ECDSA P-256 keys, and `auto_rotate_period`;
   - renewing or cross-signing a root CA;
   - one maker lookup per placeholder swap.
4. FIPS past step 1, once the user decides.

**State, 2026-12-05 19:45.** The sixty-seventh review is done, and every finding from it is fixed on main, including its four live security bugs. Landed since 15:05, each with main's CI green:
- #1941: `roll secrets rotators` and `placeholders` got help headings. #1915 had left main's roll-cli test red.
- #1945, security (the 67th's Kubernetes items):
  - the operator logs in as a service account only when its `roll.sh/rollsecrets` annotation names the RollSecret or `*`, checked on every pass; a refused RollSecret keeps its Secret's data and shows `ServiceAccountNotOptedIn` and the command that fixes it;
  - the Go client, and with it the CSI provider and the operator, never follows a redirect, and its default HTTP client times out after 60 s.
- #1947: no client follows a redirect (TypeScript, Python, Java, .NET, Ruby). A .NET caller's own `HttpClient` must set `AllowAutoRedirect = false`.
- #1957, security (the 67th's server items):
  - `roll_oidc::admits` is the one rule for all four workload gates (secrets' identities, roll-access's machine clients, roll apps, roll previews): a GitHub `pull_request_target` or `workflow_run` run passes only when the rule names `event_name`. Login audit rows keep capped run claims, never the token;
  - a `leaked: true` report, a break-glass push and every GitHub App push roll code reads revoke roll's own tokens through `Access::revoke_leaked`;
  - a decoy token's 401 answers first and records the hit afterwards;
  - a leak scan never revokes a decoy (a push holding one is still blocked as a leak);
  - a retired issuer key can be pulled from the audit digests' legacy list.

In flight: nothing of roll secrets'. FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. The sixty-eighth review (cold, read only). Candidates with no cold read lately:
   - syncs to outside platforms (`syncs.rs` and its providers) and exports (`exports.rs`, `dead_exports`);
   - the gateways and the intercept proxy's connection handling (`gateways.rs`, `intercept.rs`);
   - Terraform, Ansible and the operator chart's defaults.
2. Follow-ups:
   - GitHub App pushes to repos not linked to a secrets project aren't scanned, so a roll token there isn't revoked (code-control);
   - a Health warning for GitHub identities that name neither `event_name` nor `job_workflow_ref`;
   - .NET: take a handler instead of an `HttpClient`, so redirects are off whatever the caller passes.
3. The 65th's remaining gaps:
   - transit RSA and ECDSA P-256 keys, and `auto_rotate_period`;
   - renewing or cross-signing a root CA;
   - one maker lookup per placeholder swap.
4. FIPS past step 1, once the user decides.

**State, 2026-12-05 15:05.** The sixty-fourth, sixty-fifth and sixty-sixth reviews are done. Every finding from them is fixed on main, including the sixty-sixth's five live security bugs. Landed since 09:05, each with main's CI green:
- #1920, security (the 64th's item 4): environment protection and folder policies are a standing admin's, from a signed-in session (`.standing()` and `session_only`). So are applying and rolling back with `bypass`; rollback had no standing check before.
- #1922: docs, the approval policies refuse a call through roll MCP too.
- #1923, security (the 66th's client items):
  - the GitHub Action escapes `::add-mask::` (a `%25` value was masked as another string), masks multi-line values line by line, and refuses non-loopback `http://`;
  - Ruby, Python, TypeScript and Go raise their own error on a malformed 200, quoting no body;
  - the Lambda extension issues once per dynamic folder (single-flight) and revokes its leases at SHUTDOWN;
  - every client has `revoke`.
- #1927, security (the 66th's server items):
  - a restore carrying protection, folder policies or break-glass needs a standing admin's session, checked before anything is written;
  - an environment's slug rename needs one too, and is refused while a membership, token rule or identity names either slug, unless confirmed;
  - setting break-glass needs one (clearing it doesn't);
  - lifting a freeze is a standing admin's.
- #1936, security: those checks, and bypass, refuse a call through roll MCP even on a person's own session (`ThroughMcp`, from the gate's `McpCall`), as the gate's `session_only` rows do.
- #1937 (the 65th's gaps):
  - a rotator registered with `test: true` tests each new value before it's served; a failure revokes it and keeps the old one;
  - placeholders swap inside `Authorization: Basic` and percent-encoded query values;
  - `POST …/totp/verify` answers only `{valid}`. It needs `write`, locks after five wrong codes in 15 minutes, accepts each code once, and has no MCP tool.
- From the other threads: roll apps' #1899 landed. A failed own `no-inherit` link key is left out of a resolve in ForApps; only the link's own failures are skipped, never a refusal of the whole resolve.

In flight: nothing of roll secrets'. FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. The sixty-seventh review (cold, read only). Candidates with no cold read lately:
   - workload identities and roll's issuer (`identities.rs`, `issuer.rs`, `roll-oidc`);
   - leaks and decoys after #1885 (`leaks.rs`, `decoys.rs`, `leak_alerts.rs`);
   - the Kubernetes operator and CSI provider since #1836;
   - the dashboard's secrets pages since #1915 and #1937.
2. The 65th's remaining gaps:
   - transit RSA and ECDSA P-256 keys, and `auto_rotate_period`;
   - renewing or cross-signing a root CA;
   - one maker lookup per placeholder swap.
3. FIPS past step 1, once the user decides.

**State, 2026-12-05 09:05.** The sixty-fourth review's fixes have landed, except one in flight. The sixty-fifth review is done, and every finding from it is fixed on main, including its two live security bugs. Landed since 01:30, each with main's CI green:
- #1885, security (the 64th's items 1–3), a batch move:
  - a decoy's name no longer shows in a 409;
  - an approved move checks its source again when it's applied;
  - every move needs `reveal` at its source.
- #1893: `ROLL_SECRETS_SYNC_FAKE` (loopback only, with a startup warning and a Health finding), for the dashboard thread's harness.
- #1902 (the 64th's approvals UX):
  - approvers get mail;
  - an approval expires after `approval_ttl_days`;
  - a move's value shows to those who can reveal it;
  - a rejected request can be reopened;
  - `role:admin` counts the project's owners;
  - a named `bypass` list.
- #1911 (the 64th's follow-ups):
  - backups carry the protection fields;
  - environment-delete and leak-rotation requests mail their approvers too;
  - `secrets_reopen_request` is an MCP tool;
  - change requests stay in `secrets.values`, and imports from and exports to other managers move to `secrets.integrations`.
- #1908, security (the 65th's items 1–4):
  - re-pointing an AWS role's ARN or trust makes the caller its maker;
  - a role or IAM user can't move to another AWS account while keys made through it are live or in their grace, so a revocation can't report success against the wrong account;
  - IAM user rotations check the role's maker;
  - transit's archived keys, the proxy's outgoing requests and the STS call redact themselves in `Debug`, and the scanner catches fields like theirs.
- #1915 (the 65th's gaps):
  - transit batches answer per item and open only the key versions a call needs;
  - a CA certificate's revocation takes an RFC 5280 reason, carried by the CRL and OCSP;
  - the CLI gained `roll secrets rotators`, `placeholders`, transit `rewrap`, `datakey`, `hmac-verify` and `retire`, and `cas revoke --reason`;
  - the dashboard can delete a transit key, retire its older versions, and give a revocation reason.
- From the other threads: roll apps' #1899 writes Postgres and Redis link keys as the caller, tagged `no-inherit`.

In flight: the 64th's item 4, an elevated admin toggling protection or folder policies. Protection, folder-policy, bypass and rollback routes become `.standing()` and `session_only`. FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. Land the 64th's item 4.
2. The sixty-sixth review (cold, read only). Candidates with no cold read lately:
   - the elevation flow end to end after #1753 and item 4 (`elevations.rs`, roll-access's asks);
   - the runtime clients' sealed resolves and caches (all six);
   - the GitHub Action and the Lambda extension.
3. The 65th's product gaps, best first:
   - a rotator `test` step before a new value is served (AWS Secrets Manager's testSecret);
   - placeholders in Basic auth and percent-encoded query values;
   - `…/totp/verify`, and generating a seed with its QR code;
   - transit RSA and ECDSA P-256 signing keys (RS256 and ES256), and `auto_rotate_period`;
   - renewing or cross-signing a root CA;
   - one maker lookup per placeholder swap on the proxy's hot path.
4. FIPS past step 1, once the user decides.

**State, 2026-12-05 01:30.** The sixty-third review is done, and every finding from it is fixed on main, including its one live security bug. Landed since 17:00, each with main's CI green:
- #1859, security (the 63rd's item 1): a restored sync starts with no `made` names, an empty `state` and no `remote_id`, so nothing a backup archive carries grants authority. A restore takes only `admin`.
- #1866: `roll run --watch` and `render --watch`.
  - A failed re-read is retried with backoff.
  - A restart stops the whole command: a process group on Unix (the terminal is handed over for dev servers), a job object on Windows.
  - A refused token ends the watch with one line and a non-zero exit.
- #1862 (dashboard and clients):
  - every copy of a secret clears from the clipboard after 90 s;
  - "set in several environments" retries only what's left;
  - Health's fixes send `if_version` and update in place;
  - all six clients wrap network errors in their own type and retry GETs twice.
- #1873:
  - A server-side batch `move` (same environment, sensitive keys too, history kept, no reveal), and the dashboard's bulk move uses it.
  - The request page shows who asked.
  - `--watch` stops a command whose environment becomes protected.
  - Windows `--fallback` files are owner-only.
  - The CLI, all six clients, the operator, Terraform and Ansible refuse a non-loopback `http://` API unless `ROLL_INSECURE_HTTP=1` (or their own option). The upgrade table is in docs/secrets.md.
- #1871: for roll apps' env-links, a reserved `no-inherit` tag (a based environment doesn't inherit the key) and `Secrets::retire_previous_now`, which revokes a managed key's previous credential before its grace ends.
- From the other threads:
  - roll MCP's #1876: `roll mcp audit verify --file` fails on an unsigned tail too.
  - roll apps' #1850: a service's folder goes at purge, through `delete_folder_as_maker`.

In flight: nothing of roll secrets'. FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. The sixty-fourth review (cold, read only). Candidates with no cold read lately:
   - the change-request flow end to end (`requests.rs`: open, review, apply, bypass);
   - folder policies;
   - the decoy keys and their alerts;
   - the one-time share links.
2. FIPS past step 1, once the user decides.
3. Whatever the sixty-fourth review finds.

**State, 2026-12-04 17:00.** The sixty-second review is done, and every finding from it is fixed on main, including its one live security bug. Landed since 13:00, each with main's CI green:
- #1839, security (the 62nd's item 1): a GitHub sync writes and deletes only secrets it created.
  - Each sync keeps a `made` record and looks a new name up before writing it.
  - An org, repo or environment secret roll didn't make is never overwritten, narrowed or deleted; that key shows on Health and the rest still push.
  - Repo syncs had the same flaw and are fixed too.
  - docs/secrets.md lists the GitHub App permissions each kind needs.
- #1836: the Kubernetes pieces (the 62nd's items 3–5).
  - The CSI provider uses only roll's own token audience and an admin-set API list, so a SecretProviderClass can no longer send a pod's token to any URL. It needs `-api` (or the chart's `apiUrl`) to start.
  - The operator's ClusterRole can set `rollsecrets/finalizers` (OpenShift), and its updates keep other tools' labels and annotations.
- #1855: backups and the audit chain (the 62nd's items 2 and 5).
  - Backups up to 48 MiB restore and verify; a larger one is refused when written, and `backup_failing` shows on Health.
  - A restore that stops part-way resumes without issuing anything twice.
  - A restored break-glass list goes through its normal checks.
  - A restored sync's template is checked.
  - `audit verify --file` fails on rows after the last signed digest unless `--allow-unsigned-tail` is passed.
- From the other threads:
  - roll apps' #1850 deletes a service's `/services/<id>` folder at purge, as whoever deleted the service, through a narrow `delete_folder_as_maker`, never a public `maker_caller`.
  - roll MCP was told `roll mcp audit verify` still passes an unsigned tail.

In flight: nothing of roll secrets'. FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. The sixty-third review (cold, read only). Candidates with no cold read lately:
   - the dashboard's secrets pages (`components/secrets`, the editor, diff, Health, the grid);
   - the CLI's `roll run` and `--watch` paths;
   - the Python, Java, .NET and Ruby clients' error paths.
2. FIPS past step 1, once the user decides.
3. Whatever the sixty-third review finds.

**State, 2026-12-04 13:00.** The sixty-first review is done, and every finding from it is fixed on main, including its one live security bug. roll MCP's gap review 3 found one more in roll secrets, and that's fixed too. Landed since 05:00, each with main's CI green:
- #1789: offboarding a person ends their gateway token at once (a test; nothing needed fixing).
- The sixty-first review's fixes:
  - #1803, security:
    - A certificate sync refuses a credential that any `sensitive` key holds, at create and at every push, and a forced `…/run` never pushes a key the resolver refused.
    - A push re-checks that its maker may still make the sync (`admin`). One that can't stops and shows on Health (`sync_stopped`).
    - An overtaken push can't overwrite a newer one's record (a generation fence), and if it sent anything the next push resends every key.
  - #1806:
    - The long-poll counts each workload login separately (32 each, at most 512 per identity).
    - `due_for_source` is an indexed lookup.
    - Deploy-hook URLs are sealed.
    - The JWKS cache evicts its oldest issuer when full.
    - Deleting a folder pauses its syncs and keeps their targets' values (roll apps' `/services/<id>` folders rely on this).
  - #1792: the TypeScript client's `Values` names only keys when logged, and it gains `export`.
  - #1823:
    - Health warns about GitHub identities not pinned to `repository_owner_id` or `repository_id`.
    - CircleCI and Bitbucket Pipelines are shared issuers, so a login's subject must name one project or repository.
- #1807, security (roll MCP's gap review 3): reviewing a change request needs the person's signed-in session (`session_only` on roll-access's catalogue row), and every token gets a 403 with the dashboard link. On a server with no sign-in, only the operator's token reviews.
- #1816, the sync gaps a team from Doppler or Infisical meets first:
  - GitHub organization secrets, for selected repos only, each trusted by the project at every push;
  - Dependabot secrets;
  - Vercel's `sensitive` type (default: credential-shaped names);
  - `keep_removed`;
  - key-name templates.

  It also fixed main's clippy on code-preview's tests (#1809's `preview_rules`).
- From the other threads: roll MCP will add a security-checkup finding for trusted machine clients whose issuer became shared.

In flight: nothing of roll secrets'. FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Ranked next:
1. The sixty-second review (cold, read only). Candidates with no cold read lately:
   - backups and restore (`backup*.rs`, sealed rows, restore order);
   - the audit chain and signed digests (`roll-secrets-chain`, `audit verify`);
   - the Kubernetes operator and the CSI provider (`sdk/kubernetes-operator`, `sdk/csi-provider`).
2. FIPS past step 1, once the user decides.
3. Whatever the sixty-second review finds.

**State, 2026-12-04 05:00.** The fifty-ninth and sixtieth reviews are done, and every finding from both is fixed on main. The fifty-ninth found two live security bugs in elevation, the sixtieth one in public certificates. FIPS step 1 and elevation part 4 are built. Landed since 13:30, each with main's CI green:
- The fifty-eighth review's last items: #1746 (roll queues refuses to re-password a link's user, Cloud KMS takes `external_account` and checks CRC32C, SSH critical options) and #1757 (`ssh-cas sign-user --source-address/--force-command`).
- #1753: elevation part 4. It adds the `access_request`, `access_elevations` and `access_end` MCP tools, and "Request access" on a member's 403. A token's ask waits `unconfirmed` until its person confirms it in a session (`TOKEN_ELEVATION_ASKS_NEED_THE_PERSON`, roll MCP's condition). #1780: the confirm link opens that step on the Members tab.
- #1761: FIPS step 1. It adds a `fips` build of rolld and `roll` on aws-lc-rs's FIPS module, which refuses to start outside FIPS mode, and PKCS#11's SHA-1 OAEP fallback is refused there. Every TLS config takes its provider from `roll-tls`. #1770 moved roll search's SMTP onto it, and #1771 makes CI run roll-tls's test.
- #1766: Vault Transit against a real OpenBao 2.7.3 in `--docker`, which accepted every field roll sends.
- The fifty-ninth review's fixes:
  - #1776, security:
    - Elevation chain rows are keyed by (elevation, event), never matched on text a tenant wrote.
    - A credential is clamped to the elevation that covers its own environment.
    - Ordinary approvals share elevations' `counted_again` retry, so two approvers at once can't leave one stuck.
    - A session ask never merges into a token's draft.
  - #1768: a CA link's issues and managed rotations re-check whoever linked it (`linked_by`). An SSH CA sets its own options. GCP federation reads EKS credentials.
- The sixtieth review's fixes:
  - #1787, security:
    - Linking a public certificate asks project-wide `reveal` and `write`, and `confirm` is never a permission.
    - A leak report revokes at the CA only when the reporter could reveal the key wherever it's linked; otherwise the revocation is held for an admin.
    - Turning ACME pre-authorization off ends the unproven authorizations.
    - Revocation reasons reach the CRL and OCSP.
    - A project admin's gateway token connects through the gate. #1789 checks that offboarding ends it at once.
  - #1783: public-certificate renewal asks are counted. A failed asked renewal is retried hourly, and a mid-order name change keeps its ask.
- From the other threads:
  - roll MCP's #1767: a policy what-if on one decide-as-the-gate function.
  - roll MCP's #1775: `acting_may` decides through it.
  - roll MCP's #1749: DPoP tokens for `roll login`.

In flight: nothing of roll secrets' beyond #1789. FIPS past step 1 waits on the user's four decisions:
- MD5 and SHA-1 for non-security uses;
- argon2 or PBKDF2;
- Ed25519 or P-256;
- the P-256 sealed box in all six clients at once.

Agreed with roll apps for their Next item 11: a service's own variables live in `/services/<service id>` (keyed by id, never the name), read after `/` and never a sibling's.

Ranked next:
1. The sixty-first review (cold, read only). Candidates with no cold read lately: syncs and exports (`syncs.rs`, `dead_exports`), workload identities after #1666, and the runtime clients' watch paths.
2. FIPS past step 1, once the user decides.
3. Whatever the sixty-first review finds.

**State, 2026-12-03 13:30.** The fifty-eighth review is done. It found four live security bugs on main, all in roll secrets and roll access: three are fixed and landed, and the fourth (#1746's items) is landing. The root of trust beyond AWS KMS is built. Landed since 06:15, each with main's CI green:
- #1709: the gate decides a share in the environment and folder its `from` names (the 56th review's item 6).
- #1715: the 57th review's items 4 and 5. Queue credentials, storage, tasks and search key rotations need `admin` plus `reveal`, and roll code stops blocking on a credential its provider confirmed invalid.
- #1727: a live rotation's product call waits at most 5 minutes (20 through roll apps). After that it's recorded as one that may have changed.
- The root of trust, one wrapper at a time in `roll-secrets-wrap`:
  - #1723: Azure Key Vault and Managed HSM (`ROLL_SECRET_KEY_AZURE_KV`).
  - #1726: Vault or OpenBao Transit (`ROLL_SECRET_KEY_VAULT_TRANSIT`).
  - #1741: PKCS#11 HSMs (`ROLL_SECRET_KEY_PKCS11`), tested on SoftHSM in `--docker`.
- The fifty-eighth review's fixes:
  - #1736 (item 1): linking an SSH or TLS CA asks what signing with it asks. That's `reveal` and `write` on the whole project, or one environment's writers when the CA lists `environments`, re-checked at every issue.
  - #1744 (items 2, 3, 4, 5 and 9's groups):
    - An approval rule with no approvers counts only roll's admin accounts and operator-linked chat approvers who can still sign in (`Access::rule_counts`, one function for approvals and elevations).
    - Leases end by an elevation's `until` in each key's own environment.
    - The elevation outbox marks a row only after its hooks succeed.
    - Counting and starting are one write.
    - Other tenants' groups can't be named as approvers.
  - #1734 and #1745: docs. members-v1-1.md names the real standing-rules API, and permissions.md says who counts under an approver-less rule.
- #1742: `test:secrets` lints rolld when its secrets code changes. Nothing did before, so #1727's test lint reached main (fixed by #1735).
- From the other threads:
  - roll MCP's #1720: approving a risky request takes a fresh passkey or TOTP.
  - roll MCP's #1739: `roll mcp adopt`.
  - roll MCP's #1749: DPoP sender-constrained tokens, used by `roll login`.

In flight (each a PR or a branch):
- #1746: the 58th review's items 7, 8 and 9.
  - roll queues refuses to re-password a link's user (409).
  - Cloud KMS takes Google's `external_account` credentials and checks CRC32C.
  - SSH certificates take `source_address` and `force_command`.
- #1753: elevation part 4. It adds the `access_request`, `access_elevations` and `access_end` MCP tools, and "Request access" on a member's 403. It waits on roll MCP's yes to `TOKENS_ASK_FOR_ELEVATION` (a person's token may ask; the elevation still never reaches it, D19).
- FIPS step 1: a `fips` build of rolld and `roll` on aws-lc-rs's FIPS module, which refuses to start when FIPS mode is off. Four decisions wait on the user: MD5 and SHA-1 for non-security uses, argon2 or PBKDF2, Ed25519 or P-256, and the P-256 sealed box in all six clients at once.

Ranked next:
1. The work in flight above.
2. The fifty-ninth review (cold, read only), once #1746 and #1753 have landed.
3. FIPS past step 1, once the user has decided the four questions.

**State, 2026-12-03 06:15.** The fifty-seventh review is done. It found four live security bugs on main: three in roll secrets, all fixed, and one in other products' routes, which is in flight. It also found a UX gap, now in flight. The fifty-sixth review's live bugs are all fixed. Landed since 14:15, each with main's CI green:
- #1637: `roll login` → `roll run` works for a person. The `developer` preset belongs to roll's own CLI only (the fixed `roll-cli` client: loopback redirects and the device flow). PKCE S256 is required for every client.
- #1643: the UX review's items 5, 7, 8 and 9–17: overrides as their own rows, people by name, phone widths, the Add form, Paste .env, the clipboard clear and the CLI fixes.
- #1654: the 55th review's items 5 and 6: Kubernetes namespace allowlists, and the scrub catching JSON-escaped echoes.
- #1658: the UX review's items 2 and 3. Leaks stay on Health until the key's value changes. `plain` keys aren't flagged. Findings can be dismissed, and each has a severity. `roll secrets health --fail-on`.
- #1663: the mount test waits for its stderr reader; it was flaky under load.
- #1666: a workload identity re-checks roll-oidc's shared-issuer rule at every login, and Health lists the identities that now fail (`identity_refused`).
- #1669 and #1714: time-boxed elevation, built.
  - #1669 is the API and enforcement.
  - #1714 is the dashboard, the CLI, mail to approvers, chain rows, and leases and shares ending by `until`.
  - D19: an elevation reaches only the person's sessions and `roll login`, never their other tokens (`ELEVATION_REACHES_OTHER_TOKENS = false`).
- #1680: a new Redis, NoSQL or app-role password needs `admin` plus `reveal` for its answer (the 55th review's item 3).
- #1681: docs for the project list's filter, and for an approval on a route with no environment in its path.
- #1686: the 56th review's items 1, 2, 3, 5 and 7.
  - Leak rotations need the reporter's rights.
  - The sweeper is fair: 4 at a time per node, one per project.
  - It checks that the key still holds the leaked credential.
  - Lapsed claims are retried.
  - A gateway link needs a rule that names the gateway.
- #1701: the deployment key's wrapper interface, and Google Cloud KMS (`ROLL_SECRET_KEY_GCP_KMS`). It's step 1 of the root of trust beyond AWS KMS.
- #1707: the 57th review's items 1, 2, 3, 6 and 7.
  - A brought key version needs `reveal` and is refused on a key roll made.
  - A relinked leak is `failed`, not `rotated`.
  - The heartbeat stops at 45 minutes.
  - The scrub catches .NET's and Python's JSON escapes and escaped base64.
- From the other threads:
  - roll MCP's #1660: roll-access's trusted machine clients re-check the shared-issuer rule, and GitHub Enterprise's issuer is shared.
  - roll MCP's #1687: docs/mcp.md names `developer` as #354's only exception.

In flight (each a PR or a branch):
- #1709: the gate decides a share in the environment and folder its `from` names (the 56th review's item 6). roll MCP approved it, and it's landing.
- #1715: the 57th review's item 4: queue credentials, storage, tasks and search key rotations need `admin` plus `reveal`. roll MCP asked for the tasks and search rows, and roll search agreed. Also item 5: roll code stops blocking on a credential its provider confirmed invalid.
- Azure Key Vault: step 2 of the root of trust.

Ranked next:
1. The work in flight above.
2. The rest of the root of trust: PKCS#11 and Vault Transit, then a FIPS build on aws-lc-rs.
3. Elevation's part 4: MCP tools, "Request access" on every 403, and tool-list-changed notifications.
4. A request timeout on rolld's in-process product calls for rotations, reported as "may have changed". #1707 left this out.
5. The fifty-eighth review (cold, read only), once #1715 has landed.

**State, 2026-12-02 14:15.** The fifty-sixth review is done. On main it found three live bugs, all in leak rotation, plus one gap in an open PR (#1637). Landed since 05:00, each with main's CI green:
- #1631: a leaked live link rotates in the background, an interrupted rotation is recorded, and the 55th review's items 1, 4 and 7 are done.
- #1598: the `rust (secrets)` merge-gate job is about 12–15 s faster.
- From the other threads:
  - roll apps' #1636: the app-role rotate guard uses roll secrets' shared refusals.
  - roll MCP's #1645: tenants on the hosted fleet never hold a project's superuser. That answers the first of MCP's two questions.
  - #1635: Postgres computes are isolated per project, cut off from each other and from the host. That answers the second.
  - roll-oidc #1650: the shared-issuer rule knows every spelling that verifies. roll secrets checks it at every login, not only at save; that PR is in flight.
  - roll access' #1634: rules can carry time windows (`hours`).

What the fifty-sixth review found:
- Live bugs:
  1. A writer reporting a leak rotates a live link as the operator, past the `admin` that a manual rotate asks, and nobody re-checks the reporter.
  2. The sweeper runs queued live rotations one at a time, so one slow project holds up the others. It also doesn't check that the key still holds the leaked credential.
  3. A queued rotation whose node stopped is never retried.
- In an open PR: #1637's `developer` preset was offered to any OAuth client. It is now being limited to roll's own CLI, before #1637 lands.
- Hardening: a grant with `write` on every resource can link a gateway (item 5).
- Small items: 6 and 7.
- Fixed in this docs change: the elevation decision had landed inside "Audit log"; it now sits under "Protected environments and approvals".

In flight (each a PR or a branch):
- #1637: `roll login` → `roll run`, plus the preset fix;
- #1643: the UX review's items 5, 7, 8 and 9–17;
- #1654: the 55th review's items 5 and 6 (Kubernetes, the scrub);
- leaks you can see and act on, and Health (the UX review's items 2 and 3);
- the shared-issuer rule checked at every login;
- the 56th review's items 1, 2, 3, 5 and 7;
- time-boxed elevation;
- the deployment key's wrapper interface and Google Cloud KMS.

Ranked next:
1. The work in flight above.
2. The rest of the root of trust beyond AWS KMS: Azure Key Vault, PKCS#11 and Vault Transit, then a FIPS build on aws-lc-rs.
3. The 56th review's item 6, after #1637 lands: no approved-Once rule when the route names no environment, and a docs/permissions.md line on the list filter.
4. The fifty-seventh review (cold, read only), once items 1–3 of the 56th have landed.

**State, 2026-12-02 05:00.** Landed since 21:15, each with main's CI green:
- #1602: an unseal never takes a key on its 48-bit id alone. That was the 55th review's item 2 (security).
- #1610: rolld's sealed-start test, broken since #1564, which roll search found. `pnpm test:secrets` now runs rolld's `sealed` tests too.
- #1618: the UX review's items 4 and 6.
  - Promote has a review step and `--dry-run`, and leaves per-environment keys unticked.
  - Change requests show their person, don't offer Approve to their author, and need a reason to apply without approval.
- From the other threads:
  - roll MCP's #1585: rotating an app role needs `admin`.
  - roll MCP's #1605: `NO_TRIGGERS` now resets the session's role, turns row security off, and refuses unless it runs as the superuser.
  - roll apps' #1601: a holders guard on pg-control's rotate route.

The two items the user had to decide are decided (docs/secrets.md):
- time-boxed elevation, option (a) of D13 to D17;
- the root of trust beyond AWS KMS: a wrapper interface, then GCP KMS, Azure Key Vault, PKCS#11 and Vault Transit, plus a FIPS build on aws-lc-rs.

In flight:
- the 55th review's items 1, 4 and 7 (rotation), and 5 and 6 (Kubernetes, the scrub);
- the UX review's items 1 (`roll login` → `roll run`), 2 and 3 (leaks and Health), and 5, 7, 8 and the rest;
- `rust (secrets)` under 35 s.

Ranked next:
1. The work in flight above.
2. Time-boxed elevation for people, as decided (members v1.1, phase 2).
3. The root of trust beyond AWS KMS, and a FIPS build, as decided.
4. The fifty-sixth review.
5. roll MCP's two questions for the user: should the hosted fleet hand tenants the superuser at all, and should each project get its own network.

**State, 2026-12-01 21:15.** The fifty-fifth review is done. It found two live bugs in roll secrets, and one in another thread's route that is now fixed. Landed since 15:15, each with main's CI green:
- #1543 (b5dfa889b): rotating a Postgres link's app role, with the 54th's items 1, 2, 4 and 5.
  - It goes through roll apps' rotate when its services hold the role, and through pg-control's `app-role {"rotate": true}` when none do, always as the caller. Redis and NoSQL rotations go as the caller too.
  - A rotation that may have changed the credential is recorded even when it failed.
  - It refuses (409) when an apps environment's branch holds the role, or when roll apps runs elsewhere in the fleet but not here (`runs_on`).
  - `live_rotations` claims make a retry answer the pending rotation, and the request answers 202 after 50 s.
- #1581 (de88cd50b): a sealed answer's context names the folder (v2, which all six clients ask for and enforce; v1 for older clients), plus the 54th's remaining SDK leftovers.
- From the other threads:
  - roll MCP's #1585 (eac210432): `app-role` with `rotate` is `admin` on the Postgres project, so rotating a Postgres link needs `admin` there.
  - roll apps' #1566: SCRAM verifiers everywhere.
  - roll apps' review 13 found the old cleartext `ALTER ROLE … PASSWORD` rows in `pg_stat_statements`; its follow-up clears them.

In flight, from the 55th review:
- items 1, 4 and 7: a leak's live rotation is queued for the sweeper, not run inline in a change's GET or the merge queue (live since #1564 and #1543 met); an interrupted rotation is recorded; a slow non-live rotation answers 202; `runs_on` ignores a lapsed lease;
- item 2 (security, live for deployments on the two-part setting): an unseal checks the full 128-bit key check whenever one is stored, and otherwise needs a real decrypt, not the 48-bit id alone;
- items 5 and 6: a Kubernetes registration bounds namespaces and cluster-wide rules; the response scrub catches JSON-escaped echoes;
- a UX review of the dashboard and the CLI against the category.

Asked of the other threads: `admin` for Redis's and NoSQL's `password` routes (roll MCP); a holders guard on pg-control's rotate route (roll apps, r13).

Ranked next:
1. The 55th's items above, then the UX review's ranked items.
2. The fifty-sixth review.
3. Items 7 and 8 of the 11:30 ranking (the user's call).
4. roll MCP's two questions for the user: should the hosted fleet hand tenants the superuser at all, and should each project get its own network.

**State, 2026-12-01 15:15.** The fifty-fourth review is done. It found three live bugs: two in an open PR (#1543) and one on main. Landed since 22:10, each with main's CI green:
- #1564 (df3382976): items 8 and 9.
  - A sealed start refuses a key split forged from the public set id. `ROLL_SECRET_KEY_SEALED` gains a 128-bit key check. The old two-part setting still works on a store that can check its own key, and logs its new form.
  - The leak scan matches a leaked live credential (a link's `DATABASE_URL`) against `live_fingerprints`, current rotation only, and rotates it with `leaks.rotate = managed`.
  - The spliced head-MAC bullet is restored.
- #1567 (f7261fb5a): items 3, 6 and 7 in all six clients.
  - Watches back off after a failed read, honouring `Retry-After` (live on main: a lost `reveal` or a 429 made every app hammer rolld).
  - A sealed box opens only as the environment and consumer asked for.
  - TOTP codes, AWS credentials and Go's `Values`/`Client` redact themselves.
  - Java's Spring watch stops for good on close, which fixes a flaky CI test.
- From the other threads, for the review:
  - roll apps' #1566 (dbf1721f0): `Apps::environments_holding`, and pg-control sends SCRAM verifiers everywhere. No cleartext password reaches a compute: the app role, its rotation, and the per-query roles.

In flight:
- #1543: rotating a Postgres link's app role. Before it lands, it gets the review's items 1, 2, 4 and 5:
  - pg-control is called as the caller (Redis and NoSQL rotations too);
  - a rotation is recorded whenever the credential may have changed;
  - it refuses when roll apps can't be seen, or when an environment branch holds the role;
  - it answers 202 instead of waiting past the proxy's 100 s.
- A v2 sealed context that names the folder (so a box for one folder no longer opens as another), and the review's remaining SDK leftovers.

Ranked next:
1. #1543, then the sealed context: the two in flight.
2. The fifty-fifth review, once both have landed.
3. Items 7 and 8 of the 11:30 ranking (the user's call).
4. roll MCP's two questions for the user: should the hosted fleet hand tenants the superuser at all, and should each project get its own network.

**State, 2026-11-30 22:10.** The fifty-second and fifty-third reviews are done. Between them they found four live bugs in roll secrets, all fixed. The other threads found two superuser escalations in Postgres, and both are fixed. Landed since 06:00, each with main's CI green:
- #1493 (826d3bf2c): the 52nd's items 1–3 and the 51st's leftovers.
  - A rollback restores only shared keys and the caller's own overrides. Before, it removed or brought back a colleague's override (live).
  - A change request never opens another person's personal value (live). Personal values are no part of change requests: a personal-only change is written directly, in a protected environment too.
  - Fingerprints show only where the caller may reveal the key: in the change view, history, request items and a commit's answer.
  - Other people's personal writes are left out of audit reads, through `personal_of` beside the row.
- #1489 (0df97af24): a Postgres link hands out the branch's own role, never the project's superuser. roll MCP found this, and roll apps (#1491) and previews (#1488) changed theirs.
  - `revoke` and `renew` act only on a role `issue` makes, on the linked project's endpoint.
  - What a revoked role made goes to `roll_owner`, which the branch role is a member of.
- #1511 (651dfc8e5): the 51st's item 5. Audit rows name the admin's person (`Caller::did`), with `as_operator`, in a v2 canonical form used only by those rows. Old rows and every other row hash as before.
- #1533 (674e8e3ed): the 53rd's items 1, 3 and 5.
  - An admin's unchanged reads write one revalidate row a day, not one each time. This was live through #1511 for an hour.
  - An older `roll` says "from a newer roll" instead of "edited".
  - `changes.by` names the person.
  - The CLI's audit list marks rows done as operator.
  - A folder delete counts only what the caller sees.
- #1523 (59b27cb5d): the Go, Python, Java, .NET and Ruby clients reach parity with `@roll/secrets`. The sealed box opens in every client, and the how-to guides follow this weekend's changes.
- From the other threads:
  - roll MCP's #1505 (1b089b2db): `Grant::consented`. Only a client a person signed in themselves owns their overrides.
  - roll apps' #1509: functions run by event triggers are no longer handed to the owner role, and roll's superuser SQL fires no triggers (`NO_TRIGGERS`).
  - roll MCP's #1525 (95e11789b): functions handed over before #1509 are taken back.
  - roll previews' #1521 (a57f7ed33): masking fires no event triggers.
  - roll apps' #1520 (3ad3bc6cb): the app role can be re-passworded.

In flight:
- a Postgres link's rotation: through roll apps' rotate when its services hold the role, or pg-control's `app-role {"rotate": true}` (the 53rd's item 4).

Left:
- items 7 and 8 of the 11:30 ranking (the user's call);
- roll MCP's two questions for the user: should the hosted fleet hand tenants the superuser at all, and should each project get its own network.

**State, 2026-11-30 06:00.** The fifty-first review is done. Its first two attempts died on API errors; the second left notes and a third finished it. It found three live bugs, all fixed, and roll apps found a fourth. Landed since 20:30, each with main's CI green and after a check of the merged tree:
- #1461 (0dee0317f): item 1, live. Personal overrides were keyed by the principal, so every admin's session and the deployment's token shared one owner, `operator`: one admin's override replaced the shared value in the others' reads and the token's. A personal value is now its person's (`Caller::owner`).
  - A caller with no person reads shared values only.
  - Old `operator` rows are read by nobody and listed in Health.
  - With it: a secret request is closed only when its asker is really gone, not on a lookup that failed (roll-access's `try_grant`/`try_session`). A workload identity can't ask for values (403).
- #1460 (9e0f57113): item 2, live. The CSI provider wrote the old dotenv quoting, so a pod sourcing its `.env` ran a backtick in a value. It now ports `dotenv_value` and is checked against `dotenv-cases.json`. Names-only readers (`template_keys`, apps-build's `.env.example`) read through `dotenv_names`.
- #1478 (1d0d0a901): live, found by roll apps. Revoking a Postgres role reassigned what it made to the superuser, so a `SECURITY DEFINER` function it left ran as the superuser for any login. It now reassigns to `roll_owner`, with `search_path` pinned.
- #1480 (ae239d680): items 4, 6 and 8.
  - An admin's backups name the person (`audit.taken_by`, outside the chain's canonical form), so offboarding, Health and reach see them.
  - The maker guard's shown columns take `did()`, which leaves one reviewed exception.
  - A narrow token subscribes only to what it reads.
  - Long polls are counted per person.
- #1482 (86a9098d2): #1461's follow-ups.
  - A person's own sign-in (`rlo_…`: `roll login`, an MCP client they connected) owns their overrides; a token someone made (`rlt_…`) never does.
  - `whoami.personal` gates the dashboard's toggle.
  - Another person's personal change is left out of the change view, the list and the events.
- From the review, in the other threads:
  - roll MCP is fixing pg-control's superuser SQL: the drop guard refusing the superuser, and unpinned `search_path`.
  - roll search was told its alert webhook takes a `roll://` secret literally (item 7).

Left:
- item 5, the audit log naming every admin `operator`: it needs a design, since the actor is in the chain's canonical form;
- objects earlier revokes gave the superuser can't be told from the superuser's own;
- the audit log and change requests still name a personal write's key to the folder's readers;
- the change view gives fingerprints to callers who may only `read`;
- items 7 and 8 of the 11:30 ranking (the user's call).

In flight:
- the fifty-second review.

**State, 2026-11-29 20:30.** The fiftieth review is done. Its three items are fixed. Landed since 15:50, each with main's CI green and after a check of the merged tree:
- #1439 (6609957b3): item 2. One `.env` reader (`roll_secrets_ref::parse_dotenv`, and `lib/dotenv.ts` on the web side). `roll run --env-file`, rolld's importer, roll apps' readers, the dashboard's paste preview and the VS Code extension now read what `dotenv_value` writes, multi-line values included.
- #1443 (0d31d67a1): items 1 and 3.
  - An admin's session's ACME bindings, placeholders and dynamic leases are recorded as the person (`Caller::did`). A demoted, disabled or offboarded admin's binding stops at the next ACME request, and offboarding ends their leases.
  - A source-scan test (`no_maker_column_is_written_from_a_callers_principal`) fails when a maker column is written from a caller's principal. It has a canary of the three misses, and its reviewed exceptions are in `src/maker-not-did.txt`.
  - A secret request whose asker can no longer write is a 410 when its page loads, and no longer names the asker. It is closed and audited.
  - Health's `operator_made` also lists old ACME bindings and placeholders.
- From the review, in the other threads: roll MCP's gateway ends an offboarded person's sign-ins to upstreams (#1445).

In flight:
- the fifty-first review.

Left:
- items 7 and 8 of the 11:30 ranking (the user's call).

**State, 2026-11-29 15:50.** The forty-ninth review is done. It found two live bugs, both older than the round and both fixed. Landed since 11:50, each with main's CI green and after a check of the merged tree:
- #1421 (f2d719259): items 1, 3 and 4.
  - An admin account's exports, value requests, shares and gateways are recorded as the person (`Caller::did`), so they stop acting when the admin is demoted, disabled or offboarded. A person's token's still end with the token.
  - Health flags old `operator` rows.
  - Approvers resolve to their person through `Secrets::maker`. The operator's tokens stay separate approvers: on a server without sign-in they're the only way to tell people apart.
  - MCP's `secrets_propose` and `secrets_promote` say another person approves.
- #1415 (b62317055): item 2. One dotenv quoting (`roll_secrets_ref::dotenv_value`): single quotes first, and backticks and `$` escaped when it must double-quote, checked against dash, bash, Node, dotenv, python-dotenv, direnv and Compose. A backtick in a value no longer runs a command when the file is sourced. roll apps' own writers are fixing the same.
- From the review, in the other threads: roll previews sealed its replay sign-in bodies and uses `Reference::parse` (#1422).

In flight:
- the fiftieth review.

Left:
- items 7 and 8 of the 11:30 ranking (the user's call).


**State, 2026-11-29 11:50.** The forty-eighth review is done. It found two live bugs, both fixed. Landed since 06:40, each with main's CI green and after a check of the merged tree wherever main had moved under it:
- #1394 (2d1fdcba2): item 1, live and pre-existing. Approvals count per person, not per credential.
  - A person's session and their own tokens are one approver, and their own token can't approve their own request.
  - An admin account's review is recorded as the person, so it stops counting on demotion.
  - An identity's approval needs its own current rule too.
  - roll-cli is under the `Debug` scan, and the reviewed lists name their file.
- #1384 (487f24077): items 2 and 3. `export --format shell|dotenv` leaves out the names that steer this machine's programs (live: `eval "$(roll secrets export …)"` in an `.envrc`). The list grows by the command-valued names (`GNUMAKEFLAGS`, `CMAKE_*`, `GOCACHEPROG`, `RSYNC_RSH`, D-Bus addresses…), and the Action by `ACTIONS_*`, `RUNNER_*` and `INPUT_*`.
- #1395 (003e13c9b): the mount's dotenv pipe leaves them out too (`--allow`).
- #1389 (a024dcec7): items 4 and 5.
  - RFC 2136 reuses one connection per step and deduplicates the apex and wildcard, so 100 names at 150 ms fit the budgets.
  - A Cognito link's grace 0 adds before it deletes (only a leak deletes first).
  - The certificate sweep is ordered.
  - SigV4's signing keys are zeroed.

In flight:
- the forty-ninth review.

Left:
- items 7 and 8 of the 11:30 ranking (the user's call).


**State, 2026-11-29 06:40.** The forty-seventh review is done. It found three live bugs, all fixed. Landed since 00:20, each with main's CI green and after a check of the merged tree wherever main had moved under it:
- #1353 (123089c3d): item 1, live. `roll run` and the GitHub Action never put a name that steers the machine's own programs (`NODE_OPTIONS`, `LD_PRELOAD`, `BASH_ENV`, `PATH`…) into a command's environment from a folder. There's one list (`crates/roll-cli/src/steering.json`) with roll apps' `exec`, a byte-equal copy in the Action guarded by its test, and `--allow NAME`.
- #1363 (5bcf8c796): items 2 and 4.
  - A token's or identity's approval counts, and opts keys in, only while its grant still reaches admin there now.
  - The `Debug` scanner sees `&str`/`Box<str>`/`Bytes`/`Value` fields, tuple and one-line shapes, and `value`/`*_key` names, over code-github and code-review too. apps-control's `SecretVar` and `Gate` and code-github's installation tokens print without their secrets.
- #1360 (1fba0296b): items 3 and 5, live. One time budget per RFC 2136 check (60 s) and order (3 min), so a slow tenant server fails its own order and not the node's sweep. Orders wait for every nameserver before the CA looks. The probe and the 16-tag cap from item 6 are also done.
- #1347 (e4edaf482) and #1367 (ebdb6bbfd): managed rotation for Amazon Cognito app client secrets, through a project's AWS role.
  - `retire_original` (the maker's opt-in) gets a new client past its two full slots.
  - A leak deletes the leaked secret, never the original.
  - The Terraform provider knows every SaaS vendor, checked against the rotator table.
- #1348 (319910e7b): `roll secrets allow-use` gets its help heading. #1297 had broken roll-cli's binary tests for every thread; roll search reported it.

In flight:
- an admin's session approval recorded as the person, so it stops counting on demotion; roll-cli under the `Debug` scan;
- the forty-eighth review.

Left:
- items 7 and 8 of the 11:30 ranking (the user's call).


**State, 2026-11-29 00:20.** The forty-sixth review is done. It found no live security bug and one live correctness bug, which is fixed. Landed since 19:10, each with main's CI green and after a check of the merged tree wherever main had moved under it:
- #1323 (4dc8d9944): items 1 and 2.
  - A promote, Compare and roll search's `store_batch` keep the target key's `use-…` opt-ins and its `sensitive` tag (`names::carried_tags`). Before, a writer's promote onto an opted-in key failed, and an admin's silently dropped the opt-in.
  - An approved opt-in request applies on an approving admin's authority, named in the audit row.
- #1339 (e689171e4): item 3. A key-scoped token's digest reads only the keys its rules name (`Grants::key_names`), not the whole folder. 100 such watchers on a 2,200-key folder went from 1.25 s to 15 ms a wake. Nothing is cached, so the time doesn't depend on keys the token can't reach.
- #1332 (0ef4a27d6): items 4 and 5.
  - Every parent of the machine credential's directory is checked. A parent may be group-writable by the user's own group.
  - Every `ROLL_*_URL`/`_URI` but roll's own addresses counts as a credential.
  - The DM check runs in the right order.
- #1329 (4121a3d00): the category item. An RFC 2136 (TSIG) DNS provider for ACME (`roll-dns-update`, on hickory-proto), checked against a real BIND 9.20 once.
- #1316 (4b07109a5): roll MCP found that the Redis and MongoDB outside links didn't flush a TLS write before reading the reply. They do now.

In flight:
- managed rotation for Amazon Cognito app client secrets;
- the forty-seventh review.

Left:
- items 7 and 8 of the 11:30 ranking (the user's call).

**State, 2026-11-28 19:10.** The forty-fifth review is done, and so are items 1–6 of the 11:30 ranking below. The forty-sixth review (cold, read only) is running. Landed since 07:20, each with main's CI green and after a check of the merged tree wherever main had moved under it:
- The forty-fifth review:
  - #1286 (421929374): items 1 and 6.
    - Rotating a key needs write on every key that shares its credential. The refusal says only how many share it, and the answer names only keys the caller may read.
    - A losing Paddle rotation replaces only the credential it raced with, never a person's change.
  - #1298 (a5e76bc56): item 1's follow-up. The `rotation.succeeded` event's `sharing` is by folder, and the feed shows each reader only the folders they may read.
  - #1284 (b2dc374b6): items 2 and 3.
    - `roll apps exec` and `roll secrets render --exec` drop roll's own inherited credentials, as `roll run` does (`crate::sys::roll_credentials`, now URLs carrying a password too).
    - The install scripts' provenance check is pinned to the release's own tag (`--source-ref refs/tags/<tag>`, `--deny-self-hosted-runners`).
  - #1290 (a3a9afc58): items 4 and 7.
    - The machine credential's directory must be this user's or root's, and not writable by others unless it's sticky.
    - The scan oracle's candidate budgets are settable per `Secrets` and tested again.
    - A watch's kept key is asserted.
  - #1282 (974e0f0ea): item 5. A `discord.post` DM goes only to a member of the install's server.
- The 11:30 ranking:
  - #1297 (535998862): item 2. `use-<id>` tags, set only by an admin of the key's folder, let `use_once` read a sensitive key for that one product use (roll apps' `apps.dns`); `roll secrets allow-use`.
  - #1289 (41b835f55): item 3. A key-scoped token's digest and delta cover only its keys, so it can watch.
  - #1313 (acd277bd5): items 4–6.
    - One `Debug` scanner (`roll-debug-scan`) over roll-secrets, rolld, roll-edge and apps-control.
    - The install scripts skip prereleases.
    - rolld's `auth` test: 44.7 s → about 12 s.

In flight:
- the forty-sixth review.

Left:
- items 7 and 8 of the ranking below (the user's call).

**State, 2026-11-28 07:20.** The forty-fourth review is done. It found two live bugs, both fixed. The user then asked for lighter tests and a merge gate under a minute, which comes first. Landed since 15:45, each with main's CI green and after a check of the merged tree wherever main had moved under it:
- The forty-fourth review's live bugs, fixed in #1238 (19e9b7fd1):
  - `Secrets::use_once` read a `sensitive` key for a product's fixed host (#1225), so someone who could reveal the folder but not read the key could have roll write DNS records with it in every zone it can edit. A one-off read now never returns a sensitive key. `to` is still audited;
  - `roll run` handed the command roll's own credentials (`ROLL_ADMIN_TOKEN`, `ROLL_TOKEN`…). It now drops inherited `ROLL_*` names ending `_TOKEN`, `_TOKEN_FILE`, `_KEY`, `_PASSWORD`, `_SECRET` or `_CREDENTIAL_FILE`, unless the project sets that name itself; `--keep-roll-credentials` passes them on.
- #1239 (4a33eb72b): item 5. Every release asset gets build provenance (`actions/attest-build-provenance`). The release job checks it the way `install.sh` and `install.ps1` do (`gh attestation verify`, `ROLL_VERIFY=auto|attestation|checksum`), and step 0 shows the manual check and the from-source prerequisites.
- #1244 (0f1da4f13): items 3 and 4.
  - A Paddle rotation holds its claim until its write, so the secret ends on the key Paddle keeps.
  - Route 53 claims are keyed by hosted zone, and a claim held over an hour is a problem on the registration.
- #1241 (14f6055f0): items 6 and 7.
  - The machine credential file is refused if another user owns it or can write it. Its directory is made 0700, and it's tied to the server that made it.
  - A bare break-glass login counts only while the pushing token is scan-only now (asked of roll-access, never the column).
- #1247 (68600ac85): item 8. `Grants::limits_keys` has no default, so no wrapper can silently widen a key-scoped grant.
- #1249 (af1754e64): items 9 and 10.
  - The open gate's 421 names `ROLL_DASHBOARD_ORIGIN` and `ROLL_ADMIN_TOKEN`, and `*.localhost` Hosts are answered (never as an Origin, never the preview domain), with an end-to-end test in `rolld/tests/auth.rs`.
  - GitHub's `public` and `repository` events flip a link's `private`.
- #1226 (42e5a8c43): key-scoped secrets rules (`keys: [..]`), reviewed by roll MCP.
- #1256 (5475474ba): from roll search's review of #1211. roll's one Discord bot posted wherever a tenant named a channel, which roll secrets' notifications allowed. Every Discord post or edit through an install now checks that the channel is in the install's server.
- #1242 (08fd495bb): the merge gate's only job over a minute was `sdk` (72 s). It's now `sdk-go` (one `go` command over a `go.work`, cached: 19 s warm, 52 s cold) and `sdk` (32 s). The Terraform provider's tests run in parallel (27 s → 5 s), and the operator's long-poll test no longer waits out a held poll (3.1 s → 0.16 s).

In flight:
- lighter tests: the roll-secrets crate (api.rs's 164 tests, nodes, units), and rolld, the CLI, the dashboard and the SDKs (measured: `pnpm test:secrets` 139.5 s → 106.2 s warm, 330 → 322 Rust tests, 32 → 25 dashboard tests, before the crate's cut);
- #1257: a key-scoped token's watch says at the start why it can't watch (item 8's UX half). Per-key watching is left.

Left:
- the forty-fifth review, after the test cut;
- the `discord.post` step's DM path can still DM anyone who shares a server with roll's bot (roll code's).

**Ranked, 2026-11-28 11:30** (after the forty-fourth review and the test cut; from a review of main cd16808b1 against Vault/OpenBao, Infisical, Doppler, AWS Secrets Manager, Akeyless and 1Password; the forty-fifth review runs alongside and adds its own):

1. **The `discord.post` step DMs anyone who shares a server with roll's bot** (security, S; fixing in `fix/discord-dm-in-guild`).
   - #1256 tied channels to the install's server, but a step's `user` still opens a DM with any Discord user id.
   - Fix: the user must be a member of the install's server (`guild_member`) before the DM is opened.
2. **A sensitive key a product may use once, by its owner's opt-in** (completeness and integration, M).
   - #1238 refuses every sensitive key in `use_once`, so roll apps' Cloudflare DNS needs a plain key.
   - AWS's resource policies and Vault's per-path policies let a key's owner name the one consumer.
   - Fix: a tag the key's admin sets (`use:apps.dns`), checked with the caller's `reveal`, audited, never for an untrusted caller.
3. **Per-key watching for key-scoped tokens** (completeness, M).
   - #1257 says why a key-scoped token can't watch. A digest over just the token's keys (server, CLI, the SDKs' `watch`) would let it watch.
4. **The `Debug` canary beyond roll-secrets** (hardening, S).
   - rolld's clap `Args`, roll-edge and apps-control derive `Debug` over credential fields that nothing prints today. Run the same source scan over them, with a reviewed list.
5. **`install.sh` and `install.ps1` pick the newest `cli-v*` release, prereleases included** (S).
   - Filter `"prerelease": true`, and say so when `ROLL_VERSION` names one.
6. **rolld's `auth` test is now the slowest part of `pnpm test:secrets`** (37–49 s; tests, S–M).
   - It starts rolld for each case. One started rolld per binary, with the cases as requests, keeps the invariant at a fraction of the time.
7. **People: time-boxed elevation and access requests for people** (completeness, L; the user's call, D13/D14/D16). Infisical's and Akeyless's access requests, Vault's control groups.
8. **The root of trust beyond AWS KMS, and FIPS** (L; the user's call).

**State, 2026-11-27 15:45.** The forty-third review is done. It found two live bugs, both fixed. Landed since 05:00, each with main's CI green and after a check of the merged tree wherever main had moved under it:
- The forty-third product review's live bugs:
  - medium: a rolld with no `ROLL_ADMIN_TOKEN` (the guide's step 0 for an evaluation) answered any `Host`, so a web page could act as the operator through DNS rebinding, or open a shell over a WebSocket. Fixed by #1193 (fedf38742), where an open gate answers only loopback hosts and step 0 gets a token, and #1202 (0d628850d), where an open gate refuses a foreign `Origin` whatever the method, after roll MCP's review;
  - low: `//` passed the 8-hour cap on a whole environment. Fixed by roll MCP in #1186, which also checks folders canonically at the gate.
- #1199 (df9d5d905): item 8. `import --check` exits 2, naming how many keys weren't compared.
- #1225 (97bac47b1): items 3, 7, 10 and 5 (roll secrets' half).
  - Machines' processes share one login.
  - A bare break-glass login binds only to a scan-only hook that named it first.
  - The `Debug` canary is enforced by a source scan (`debug-no-credential.txt`).
  - `use_once` reads a sensitive key only for a product's fixed host.
- #1219 (11fbd4453): items 4 and 6. A certificate's AWS role works with the documented trust condition, and Route 53 names are claimed fleet-wide and read back after `INSYNC`.
- roll MCP's #1201: item 5's lend part. A root lend is approved once only.
- #1203 (a03f8065e): Health flags a public repository whose project has `leaks.rotate` off.
- #1206 (a2be4c27f): SaaS rotation for Prisma Cloud (Palo Alto Networks), and Paddle's self-rotating keys. Netskope and Cisco aren't added, with the reasons in docs/secrets.md.
- #1188 (ac7c9b54b): rolld is released with the CLI (Linux and Apple Silicon tarballs, checksummed), `install.sh --with-rolld`, and step 0 uses it.

In flight:
- key-scoped secrets rules (#1226, `keys: [..]` on a secrets rule), reviewed by roll MCP. After it lands, roll MCP lets a lend that names its key be remembered for that key.

Left:
- the forty-fourth review.

**State, 2026-11-27 05:00.** The forty-second review is done, except item 9, which roll MCP has (docs/permissions.md's lend wording and the approval screen's remembered scope). Landed since 22:40, each with main's CI green and after a check of the merged tree wherever main had moved under it:
- #1167 (fb06af79e): item 8. The guides' step 0 runs one rolld on SQLite for an evaluation, moving-from covers Kubernetes Secrets, SOPS and CI variables, and `roll secrets import --from … --check` compares a source with roll by fingerprint without writing.
- #1172 (d1feb5b5a): item 1's rest and item 5. A break-glass login is bound to the hook token that named it (`alice@token:<id>`), and a token's total is its scan budget, so invented pushers buy nothing.
- #1173 (ef3430284): items 3 and 4. `Secrets::use_once` reads a reference nothing keeps, once, as the caller; roll apps' Cloudflare DNS token uses it, and the gate lends its folder. Machines' logins count per chain, off their maker's token cap.
- #1174 (e734da5c6): items 2, 6 and 7. Route 53 keeps other clients' `_acme-challenge` values, the panel replaces a certificate's DNS credential, and a certificate's AWS session is named `roll-public-cert-…` and limited by an inline session policy.

In flight:
- SaaS rotation for Palo Alto and the other vendors AWS added, and Paddle's self-rotating keys;
- the forty-third review.

Left:
- rolld isn't released as a binary or an image, so an evaluator needs Rust (#1167 found it);
- Health's public-repo hint.

**State, 2026-11-26 22:40.** The forty-first review is done. The forty-second (2026-11-26, cold, read only) found one live bug, which is fixed, and its other items are in flight. Landed since 08:40, each with main's CI green and after a check of the merged tree wherever main had moved under it:
- #1098 (ed973e153): the fortieth's item 1, follow-up. A token's backup carries no sync credentials or encryption key bytes.
- #1101 (5e5b346ef): the thirty-ninth's item 11, part 3. The guide moved to `docs/secrets/` (getting started, moving from another manager, platforms); docs/secrets.md is the reference. A citation check: 443 citations, none broken.
- The forty-first product review found one live local bug, low-medium. On Windows, a local user could create `%ProgramData%\roll\agent` before `--install-service` and plant the agent's token. It never shipped in a release. Landed:
  - #1108 (846eddc79): item 1, the live fix. `trusted_dir` checks owners and access lists, and its Windows test runs on both Windows runners.
  - #1103 (08c12e14b): item 6. No credential in a request's `Debug`, with a canary test, `no_debug_prints_a_credential`, that each type holding one gets a line in.
  - #1117 (84ed24957): items 3 and 4. Scan budgets per token and pusher, and break glass reported as a leak.
  - #1128 (c941bc102): items 5, 8 and 9. Machine fleets count live chains, a restore says machines need new bootstrap tokens, and MCP lists machines.
  - #1142 (24c396d34): items 2 and 7. Guardrails' token lifetime binds every grant roll-access makes: clamped for consent, step-up and remembered approvals; refused for tokens and machine clients; a day for enterprise apps under `require_expiry`. The operator's `GET /v1/secrets/policy/report` lists what's below the policy. Reviewed by roll MCP.
  - #1110 (eeb2236f3): a bind refused for `reveal` says why an approval can't stand in.
- #1144 (a3b382517): public certificates in the CLI (`roll secrets public-certs`) and the dashboard, and Route 53 for their DNS challenge (a project AWS role or an access key).
- The forty-second product review's live bug, low, came from #1117: break glass rotated a managed value for a caller with only `scan`. Fixed by #1154 (2a6771731): it rotates only where the hook's token may write, as a reported leak does.

With other threads:
- roll MCP's #1113 and #1118: a secret another product reads or writes as the caller is approved at the gate, as an exact folder allow in the grant it hands over. Binds stay refused for `ask` grants.
- roll search's #1097 keeps a cluster's admin password in a project secret, through `check_batch` (shared with `batch`).
- roll apps' #1131 writes a customer's Cloudflare DNS records with a `roll://` token, read once as the caller.

In flight (the forty-second's items):
- 1's rest and 5: a break-glass pusher bound to the hook's token, and no budget for invented pushers;
- 2, 6 and 7: Route 53 keeps other clients' challenge values, the panel replaces a DNS credential, and a certificate's AWS session is tagged;
- 3 and 4: a one-off read as the caller for a reference nothing keeps, and machines' logins off their maker's token cap.

In flight (`feature/secrets-saas-palo-alto-paddle`):
- Palo Alto rotation, as Prisma Cloud access keys of a service account (System Admin credential, each new key signed in with before it's kept);
- Paddle's model: a self-rotating vendor whose registration is the key itself. Each rotation is made with it and replaces it there, and Paddle ends the old secret (roll can't, before Paddle's grace ends). `leaks.rotate` rotates it with no grace, so the leaked one ends at once.
- Not built, with why in docs/secrets.md's SaaS section: Netskope (no API to make a token), Cisco Security Cloud Control (the rotating value is a refresh token every consumer spends) and AWS's self-rotating Palo Alto tenant key (no public API documents one).

Left:
- the forty-second's items 8 and 9 (the guides' 15-minute path with no server, and docs/permissions.md's lend wording);
- Health's public-repo hint.

**State, 2026-11-26 08:40.** The thirty-ninth and fortieth reviews are done. Landed since 2026-11-25 15:00, each with main's CI green and after a check of the merged tree wherever main had moved under it:
- #1019 (dd7420791): the thirty-ninth's item 6. `roll secrets scan --pre-receive`, and a match-only `scan` right for scanner tokens.
- #1036 (226bc65f8): item 11, part 1. `roll secrets --help` grouped under six headings, and an address list that can't be read refuses.
- #1037 (04ea6a51e): item 2, a Windows build. `roll run`, scan, render, login and the local agent as a service; install.ps1, winget and Scoop.
- #1006 (6ef229ce5): item 8, guardrails. A policy of floors every project may only tighten.

The fortieth product review (2026-11-25, cold, read only) found one live bug of the bypass kind, medium: a token with `admin` but not `reveal` could take every value, and since #1001 every registration's key, through `POST …/backup` sealed to its own key. Landed:
- #1049 (5ef394d78): item 1, the live fix. A backup and a backup verify need admin and reveal over the whole project.
- #1057 (deded187f): items 4, 6 and 10. Machine credentials are capped per project, a refresh whose answer was lost is retried safely, and an outside database's admin URL replacement moves the maker.
- #1056 (4e005025c): items 3, 5 and 7. Scan matches whole values only, the pre-receive hook fails closed on what it can't read, and break glass is named and allowed (guardrails' `no_breakglass`).
- #1077 (9b37145a4): items 9 and 12. A leak's renewals count toward the public certificate's caps, and the dashboard makes bootstrap and scan-only tokens and lists a machine's chains.
- #1073 (d2ed08d20): item 1's follow-ups, and items 2 and 8. A token's backup carries no registration keys, and its verify answers counts only (rate-limited). Schedules need admin and reveal. Reach, cut-off, offboarding and Health see backups. A restore runs the checks that making each identity and CA runs.
- #1094 (747fb4360): item 11. Pushes to GitHub repos are scanned by roll code's App, and a value found is reported, rotated and fails the commit's check.
- #1080 (fb15cbaf0): from roll search's review of its password store. No value or credential appears in a `Debug` (eight types).

With other threads:
- roll search stores a cluster's rotated admin password straight into a project secret, as the caller, through `caller_of` and `set_secret_confirmed`, with `Secrets::check_batch` (one prelude shared with `batch`) before rotating;
- roll MCP fixed roll-workspace's "everything" fixture after `scan` joined `Action::ALL` (#1038).

In flight:
- a token's backup without sync credentials or encryption key bytes (`fix/secrets-backup-token-syncs-transit`);
- the forty-first review.

Left:
- the thirty-ninth's item 11, part 3: split docs/secrets.md's guide (getting started, moving from another manager, per platform) from the reference;
- Paddle's model (keys that can only rotate themselves).

**State, 2026-11-25 15:00.** The thirty-eighth review is done, and most of the thirty-ninth (2026-11-25, cold, read only) has landed. Landed since 00:10, each with main's CI green, and after a check of the merged tree wherever main had moved under it:
- #959 (62ba416bb): the thirty-eighth's item 8. A mounted `.env`'s readers each get a whole copy, and a read roll doesn't answer says why.
- #971 (53d78cb3e): its item 6, part 2, Salesforce rotation. Paddle isn't added: its API can't create or revoke a key, only rotate the one it's called with.
- #976 (d3032de33): its item 10. Reach lists only the tokens that can name the project.
- #977 (56b349d94): the thirty-ninth's items 1 and 9, its live gap. A leaked public certificate's key is revoked at the CA (`keyCompromise`), and asked-for renewals are capped.
- #985 (611e0b0e4): items 4 and 5. A credential replacement makes the replacer the maker everywhere, and an intermediate must exclude every IP address.
- #1004 (67c8a3757): item 10. The public-certificate and notification sweeps read only what may be due.
- #1001 (eb341356b): item 7, disaster-recovery backups. Archive v2 carries CA keys and registrations, there are `restore --dry-run` and `backup verify`, and a "Disaster recovery" section covers a whole server.
- #1015 (e89350727): item 3. VMs log in without a long-lived token: GCE and Azure through their metadata servers, bare metal through bootstrap tokens and machine credentials.
- #994 (acda9f8a5): two roll-cli tests that broke gates under load (one left an orphaned `sh` loop holding the build lock), and the shared-certificate 409 says a person confirms (roll MCP's #982).
- This change: item 11's move of this list out of docs/secrets.md, which is product documentation.

In flight:
- item 8, guardrails (#1006): a policy of floors every project may only tighten;
- item 6, a pre-receive hook and a match-only scanner right;
- item 2, a Windows build of `roll`;
- item 11, part 1: grouped CLI help, and an address list that can't be read refuses.

Left:
- item 11's split of the guide (getting started, moving from another manager, per platform) from the reference, once fewer changes are editing docs/secrets.md;
- Paddle's model (keys that can only rotate themselves);
- the fortieth review, once these land.

**State, 2026-11-25 00:10.** The thirty-seventh review is done. Landed since 06:10:
- #880 (c6105209a): a value-less set needs an existing key.
- #886 (4ea3a51d9): `roll secrets mount` gives each reader its own pipe, one copy per open.
- #898 (410e8dd74): item 5b, certificate syncs to ACM, Key Vault and Cloudflare.
- #900 (bcd36b606): item 8b, "notify me" by Slack, Discord or email.
- #923 (db5752ae7): item 5c, publicly trusted certificates through ACME (dns-01 via Cloudflare), on roll apps' edge ACME client, now shared.

The thirty-eighth product review (2026-11-24, cold, read only) found one live bug, low-medium and only under `leaks.rotate = managed`: a caller who could only reveal a managed key could rotate it with no grace, repeatedly, by reporting it `leaked: true`. Landed since, each with main's CI green and most after a check of the merged tree:
- #909 (47cea7593): items 1 and 3. A reported leak rotates only where the reporter may write, at most once an hour per key, and a leak request whose key was rotated meanwhile applies as "already rotated".
- #921 (10dfd86c2): items 2 and 9. An intermediate needs a critical `nameConstraints` within its domains (or an explicit, audited `unconstrained: true`), and `DELETE …/syncs/{id}?remove=true` removes a certificate sync's object at its target.
- #925 (ab2940875): items 4 and 7. Replacing a SaaS credential moves its maker, and `leaks.rotate` is settable from the CLI and Terraform's `roll_secrets_project`.
- #945 (925f9aa09): item 5. AWS syncs take a project role, and Google and Azure syncs use workload identity federation through roll's issuer (`sub roll-secrets:<project>:sync:<id>`); Health flags stored cloud keys.
- #956 (f3da93010): item 6, part 1. SonarQube and Jenkins rotation (Jenkins verifies the new token before revoking the old), and an unknown request `state` is a 400.
- #927 (707b1e657): listing requests filters `state` in SQL and pages with a cursor, from roll MCP's gap review, mapped by their #933.

With other threads:
- search's #922 seals cluster passwords always (the thirty-sixth's item 12);
- search's #808 (create sessions held to the person's session in roll-access's evaluator, our search link's owner guard, `rekey_links`) is reviewed and approved here, and in flight there.

In flight:
- item 8, `roll secrets mount` serving concurrent readers each a whole copy, and saying so when a read fails;
- item 10, reach and the deletion preview reading only tokens that can name the project.

Left:
- item 6's other vendors (Salesforce, Paddle, Palo Alto);
- DNS providers for ACME beyond Cloudflare and Route 53.

**State, 2026-11-24 06:10.** The thirty-sixth review is done: #830 (99cb3b05e; Cloudflare, Databricks, Confluent) and #825 (the fresh-project production test) landed.

The thirty-seventh product review (2026-11-23, cold, read only, against efafbcac6) found one live bug, low-medium: an environment's deletion preview named every roll-access token on the server whose rule was "every project, environment `<slug>`". Landed since, each with main's CI green, most after a check of the merged tree:
- #847 (4d73111dd): items 1 and 9. The preview names only tokens that reach the project, judged as reach does (one shared `token_actions`) and narrowed before resolving. A sandbox copying from a deleted, recoverable project keeps its values.
- #836 (a8a5eb3b4): item 2. An agents machine's `roll://` key is sent as refused only on a refusal; anything else retries with backoff.
- #844 (c0af796a8): item 3. The events cursor moves to the head past filtered rows (an index on kinds), and a folder-scoped reader sees a change across folders, trimmed to its folders.
- #881 (3f5aaf25b): item 4. With `leaks.rotate: managed`, a leaked managed key rotates at once without grace, once per credential. A change request opens instead where approvals are needed. With `off`, the event says `rotatable` and roll code offers a Rotate button.
- #872 (c6dcb2ae7): item 5a. A CA can be an intermediate under the customer's own root (CSR, then `PUT …/cas/{id}/chain`), with name constraints narrowed and leaves carrying the chain.
- #857 (528cae7d6): item 6. Vendor-side expiry is tracked (GitLab, Databricks, Entra), `rotate_days` must beat it, and Health warns on a registration's own `credential_expires_at`.
- #850 (63a7ff4a3): item 7. `roll secrets mount .env` is a FIFO served from the CLI, never a file on disk.
- #856 (c4afb6c56): item 8, first half. An Events tab in the dashboard, live, with kind and environment filters sent to the server.
- #876 (9f3c36324): item 10. Doppler's references stay references, and Infisical and Doppler bring whole projects with folders, comments and a dry run.
- #867 (fa9400fe0): item 11. `PATCH …/saas/{id}` replaces a registration's credential in place, plus Terraform's `roll_secrets_saas_rotator` (`credential_wo`), `roll_secrets_folder_policy`, and approvals on environments.

With other threads:
- previews' #865 (8d0ddeda7): `Subject::Preview`, roll's issuer for a trusted preview's own services, reviewed here (preview subjects need an ephemeral environment);
- search's #808 (in flight): creates naming a project are held to the person's session in roll-access's shared evaluator, and our search link refuses a cluster whose owner isn't in its home project;
- roll workspace's events feed #813 (8b2470590) for roll MCP's `workspace.event`.

In flight:
- item 5b, certificate syncs to ACM, Key Vault and Cloudflare;
- a value-less set never creating a secret (roll MCP's finding);
- `roll secrets mount` serving one copy per open, however slow the reader.

Left:
- item 5c, an ACME client for public CAs;
- item 8's second half, "notify me" by Slack or email.

**State, 2026-11-23 16:50.** The thirty-fifth review is done: item 6B (#763, 5583dfbfd; `Reference::parse` moved into `crates/roll-secrets-ref`, so agent-proto, the `roll` binary and the gateway don't link roll-secrets) and 6C (#794, dbb4d65af; a refused upstream key fails closed without trying another key of that provider) landed. Also #778, the 05:20 entry below.

The thirty-sixth product review (2026-11-23, cold, read only, against 5430a1b0d) found no live security bug. Its top items were seams where the night's fixes meet each other:
1. A sandbox stopped on any broken key in its folder, not just the ones it copies.
2. An environment's delete warning didn't name the services, sandboxes, syncs, identities and tokens that read it.
3. The events feed had no value changes.
4. Reach unsealed every roll apps variable to find references.
5. The CLI didn't follow #720.
6. `roll secrets agent` kept serving after a 403.
7. An environment delete revoked credentials before deciding.
8. Offboarding walked every project.
9. Five SaaS rotators against AWS's twenty.

Landed since, each with main's CI green and most after a check of the merged tree:
- #796 (cd59a6cc8): items 1 and 6. A sandbox fails only the keys it copies; a deleted environment in its window is "unsure", so a recovery brings values back. The local agent drops a refused folder at once.
- #793 (1815bac01): item 3. `secret.changed`, `secret.deleted`, `rotation.succeeded` and `access.changed`, each in the change's own audit row.
- #798 (ccd0fcdbd): items 2, 5 and 7. The deletion preview names every reader and any break needs `confirm`. `envs rm` previews and says what happened, and `envs recover` exists. The delete decides in one write, then revokes.
- #816 (efafbcac6): items 4 and 8. roll apps keeps a `reference` column, so reach opens no value. Offboarding reads only the person's rows (`SecretsMemberRechecks`).
- #819 (3dd33c1d5): item 9, part 1. GitLab (create, then revoke), OpenAI project service accounts and Datadog keys.
- #800 (e9d6e59b5) and #803 (d40c853b1): delta reads in the operator, CSI provider and Lambda extension, and in the Python, Java, .NET and Ruby clients. All six SDKs and the Go consumers now read only what changed.
- #813 (8b2470590): roll workspace's project events feed (members, groups, invites) for roll MCP's `workspace.event`. It uses the same cursor rule as secrets' feed.

In flight:
- item 9, part 2 (Cloudflare, Databricks, Confluent);
- a test that a fresh project's developer can't reveal production (the thirty-fifth's last gap).

Left from the thirty-sixth:
- item 10 (time-boxed access for people) and item 13 (the root of trust beyond AWS KMS) are the user's call;
- item 12 (search's clear passwords without `ROLL_SECRET_KEY`) is roll search's, raised with them;
- `Watch` with a consumer still reads `/resolve` whole, because there's no delta route there.

**State, 2026-11-23 05:20.** Landed since 19:25, each with main's CI green (most after a check of the merged tree, since main moved about ten commits an hour and the merge queue's CI runs only `cargo test --lib`):
- #720 (fcafbf9fc): item 2, an environment's delete is kept for the recovery window, and a protected one's is a change request.
- #732 (de8f381a4): the events feed (`GET …/projects/{project}/events`), roll MCP's `secrets.event`.
- #743 (b19e0e201): agent-host's `pi_compaction` passes in the shared gate set (item 10).
- #744 (6010d6093): item 7, linked fields carry `{kind, ref}`. roll apps' branch environments drop only links to what they branch.
- #762 (aafd32f2f): item 8, `roll secrets agent`, the Lambda extension's surface on any machine (127.0.0.1, `X-Roll-Token`, digest-followed cache).
- #772 (296e5064e): item 10, the agents end-to-end run starts rolld on port 0 and reads `--addr-file`.
- #754 (2bb91aff8): delta reads for watchers. After a one-key change at 1,000 watchers on a 9,900-key folder, 216 → 7.7 CPU-s on SQLite and 214 → 15 on Postgres.
- #681 (90dd155df): members v1.1 phase 1, groups and SCIM Groups.

In flight:
- item 6B, an agents endpoint's key as a `roll://` reference (#763). `Reference::parse` moves into `crates/roll-secrets-ref`, so agent-proto doesn't link roll-secrets.
- the thirty-sixth product review (cold, read only).

Next after those:
- **Item 6C** (the model gateway's upstreams as `roll://`, on #763's ref crate).
- **Delta reads for the rest** (S each): the Kubernetes operator, the CSI provider and the Lambda extension don't use `Watch`, so they still read whole folders. `Watch` with a consumer goes through `/resolve`. The server's full-set fallback keeps all of them working.
- **Gate flakes under load** (another product's tests, seen on every secrets gate tonight at loads of 55–93): roll-cluster's Postgres lease and routing tests, code-control's `the_merge_queue_continues_a_dead_owners_batch` and `an_idle_sandbox_sleeps_and_a_command_wakes_it`. Each passes alone. They're roll code's and roll-cluster's tests, so they aren't fixed here.

**State, 2026-11-22 19:25.** Landed since 07:55, each with main's CI green:
- #665 (57deeb0d1): a placeholder swaps only for its own consumer; references never smuggle a bound key's value; fallbacks skip bound keys before decrypting.
- #697 (a74036a64): item 4, an offboarded person's leases, shares and sandboxes end with them.
- #688 (03e1d9520): item 1, a new project's production is protected (`approvals: 0` writes directly; existing 0-approval environments kept their requests by migration), and the default developer rule never matches production unless named.
- #705 (9d5032147): an interception CA stays live until its consumer's hosts change; the per-connection check (`intercept_ca_stands`) is one row read.
- #707 (01199a351): the first digest after a change is shared per permission view on a node. At 1,000 watchers that's 74.6 → 0.4 CPU-s on SQLite and 72.6 → 1.8 on Postgres.
- #714 (054e6edb7): item 3, reach names people, OAuth clients, services, sandboxes and who knew.
- #734 (bfebaa3fc): item 5, agents sandboxes read their copied values fresh as the copier at every start (agent37 edits env in place).
- #733 (055ab1adb): item 6 part A, reviewer provider keys as `roll://` references (`code:review:<owner>` in reach).

Other threads: previews #686 (CA reuse until hosts change), apps #689 (CA state per network).

In flight:
- item 2, environment deletes recoverable and a protected one's delete as a change request (#720);
- item 7, linked fields carry their kind;
- the event feed (`GET …/projects/{project}/events` for roll MCP's Events; the cursor taken in each row's own write);
- members v1.1 phase 1 (#681, review fixes done, merging main);
- agent-host's `pi_compaction` in the shared gate set (item 10).

New since the ranking:
- **Delta reads for watchers** (performance, M; building in `feature/secrets-delta-reads`). After a change each pod still reads all its values: about 190 CPU-s per change at 1,000 pods, bound by the database connections. A watcher holding digest X asks for what changed since X and gets only the changed keys ("Delta reads").
- **Item 6, parts B and C** (agents' endpoints and the model gateway's upstreams as `roll://`): a relay-side maker table, an `agent:<machine>` resource, the value sealed to the daemon after each `hello`, `EndpointSpec::check` taking `roll://`.

**State, 2026-11-22 07:55.** The thirty-fifth review's ranking below still stands. Since it:
- **roll apps' #603 review is closed on apps' side:**
  - #667 (listings and staleness mint nothing, the hash by binding, dynamic keys refused, an opened
    environment ends its interception);
  - #669 (the CA renews and restarts without breaking: the next CA rides in the bundle, sleeping
    environments re-mint, adopted instances roll, new hosts re-mint);
  - #674 (a deleted environment's interception state goes; which runtimes read the bundle).

  roll-intercept's leaf keys are wiped from memory (previews' #671). The response scrub is live
  (previews' #630).
- **Ours from that review:** #665 (a placeholder swaps only for its own consumer, references never
  smuggle a bound value, fallbacks skip bound keys) is gated green and re-levelling a second time,
  after apps' #667 and #669 rewrote rolld's `resolve_closed`.
- **Building:**
  - item 1, production protected by default (`fix/secrets-production-protected`);
  - item 4, offboarding (`fix/secrets-offboarding`);
  - the stampede measurement (`perf/secrets-change-stampede`);
  - members v1.1 phase 1, groups and SCIM Groups (`feature/members-groups`, option (a)).
- **Item 2 is on its PR** (`fix/secrets-env-delete-window`): a standard environment's delete is kept
  for the window and recoverable, a protected one's with approvals is a change request, the 409
  names what breaks, and `Held` counts registries and sinks.
- **Next to start, as build slots and disk allow (the server is at 88%):**
  - item 3, reach naming people, clients, services and sandboxes.

**Ranked, 2026-11-22 06:20** (the thirty-fifth product review, cold, on main 6575a213a, against
Vault/OpenBao, Infisical, Doppler, AWS, 1Password, Akeyless, Bitwarden SM, GitGuardian, Google Secret
Manager and Azure Key Vault). Every item of the thirty-fourth review that roll secrets owns is on main,
and a cold read found the new code sound where it was aimed. The new seams sit next to those fixes.
Newest entries first; older State and Ranked entries follow further down, as history.

1. **A new project's production isn't protected** (security, high, S; fixing in
   `fix/secrets-production-protected`). It's made with `protected: false`, and protection is "has a
   policy", so members' developer default (`unprotected: true`), checks and sandboxes all reach it, and
   developers write it with no request. The fix:
   - a new project's production is protected (with `approvals: 0` writing directly for a solo owner);
   - the default rule never matches `production` unless named, as D3 promised;
   - Health flags an unprotected production that others reach, and the invite sheet says what a
     developer reaches;
   - a fresh-project test.
2. **Deleting an environment erases it at once** (security and data loss, M). Its secrets, versions,
   changes and requests go behind a typed slug (`envs.rs:882`), while deleting one folder there needs a
   change request. #585's `Held` doesn't count registries (GitHub Apps, cloud accounts, outside
   databases) or sinks, so a project holding only those goes on workspace delete alone. The fix:
   - #585's window for environments (`forgotten_at`, recover, purge);
   - a protected environment's delete as a change request;
   - the 409 names the references that will break;
   - `Held` counts registries and sinks.
3. **Reach doesn't name people, OAuth clients, services or sandboxes** (governance, S–M). roll MCP's
   leak-response prompt (#661) builds its plan from reach. It gains `people` (members whose role
   reveals there), `clients` (`rlo_` by person), `services` (apps services resolving the folder, with
   their last deploy), `sandboxes` (live copies) and `knew` (people who revealed it and no longer can).
4. **An offboarded person's leases and one-time shares outlive them** (security, medium-low, S).
   Disabling an account (an admin, or SCIM deactivate or delete) doesn't run `member_changed`, so
   their dynamic credentials live out their TTL (up to 7 days) and their shares still open.
   roll-accounts' disable writes an outbox event, and rolld treats a disabled person as no member
   (fixing in `fix/secrets-offboarding`, with item 5's "a disable stops the copier's running
   sandboxes").
5. **Sandbox copies are frozen at create** (S–M; fixing in `fix/sandbox-fresh-values`). Resolve
   `secrets_from` afresh at each start as the maker (`values_as_maker`). agent37 edits the
   instance's env (`PATCH`, merged; `null` unsets) before its start, on the same disk. A member event
   or a disable stops the copier's running sandboxes (#697).
6. **roll's own AI and chat credentials can't be `roll://` references** (integration, M):
   - reviewer provider keys (code-control's own table): **done**, `bind_ref` for `code:review:<owner>`;
   - agents' endpoints (pasted or `op://`): **done**, `bind_ref` for `agent:<machine>`, sent sealed
     by the relay (`endpoint.key`);
   - the model gateway's upstreams (`env:`/file): **done**, `agent:<machine>`, sent as `gateway.upstream_key`.

   A leaked model key, the commonest leak, gets no reach, health, validity check or rotation.
   Bind with `bind_ref` and read with `resolve_as`. The daemon resolves over its machine link.
   All three are done (#733, #763, and this item's part C).
7. **apps' environments with their own data drop every linked key** (S). `Values.linked` gains
   `{name, kind, ref}`, so apps drops only what it branched.
8. **A local agent outside Lambda** (S–M): the Lambda extension's surface as a sidecar.
9. **Test gaps** for items 1–4, one per flow.
10. **Gate hygiene** (S):
    - `scripts/agents-e2e.mjs` picks rolld ports (use `--addr-file`);
    - agent-host's `pi_compaction` under the shared gate set, plausibly serde_json's `float_roundtrip`
      unified through the search crates (compare the numbers as values).
11. **Search stores cluster passwords in the clear without `ROLL_SECRET_KEY`** (in flight on #601 and
    #318; track).
12. **The root of trust beyond AWS KMS, and FIPS** (L; the user's call).

In flight from before: #665 (a placeholder swaps only for its own consumer; references never smuggle a
bound value; the fallback skips bound keys) is re-levelling on previews' #630, which made the response
scrub live. Also `perf/secrets-change-stampede` (measuring) and `feature/members-groups` (members v1.1
phase 1). Elevation waits on the user's D13, D14 and D16.

Done in #20 (merged 2026-11-15 as 1ad248420):
- the store and its crypto (the deployment key from the environment, a file, or AWS KMS);
- rolld's mount and link providers (Postgres, Redis, streams, buckets, NoSQL, search: checked
  live against a real roll search cluster), and
  rotators for values outside roll;
- `roll secrets`, `roll secrets setup` and `roll run [--watch]`;
- checks, sandboxes and previews, resolving untrusted; preview environments untrusted themselves;
- leaked secrets don't land, plus scans of a repo's default branch and history, and `roll secrets
  scan [--staged]` before a commit;
- credentials roll doesn't hold yet, by their shape: a notice on a change (a blocker with
  `roll.toml`'s `[secrets] unstored_credentials = "block"`), `.roll/secrets-allow`, and `roll secrets
  scan` listing them, refusing them `--staged`, and `--store` moving one in; the change page's
  "Store in roll" storing one from the change itself into the project the repo is trusted for;
- required and typed keys; insights, a daily notice of each environment's health, and expiry dates for values that expire
  outside roll; weak credentials; values as they were after any change; a protected environment's values that are also set in an unprotected one; read
  alerts (a machine's new address, many reveals in an hour);
- one-time sharing, and sharing across projects;
- syncs: GitHub, GitLab CI, CircleCI, Bitbucket Pipelines, Terraform Cloud, Vercel, Netlify, Render, Fly.io, Railway,
  Heroku, DigitalOcean App Platform, Cloudflare Workers, AWS
  Parameter Store and Secrets Manager, Google Secret Manager, Azure Key Vault, Kubernetes, sealed webhooks and deploy notifications;
- audit sinks, purge and retention, workload identities (OIDC logins for CI), tokens and
  identities pinned to client addresses; encrypted project backup and restore;
- the dashboard's Secrets surface, with the deployment key's source and a rotation's progress,
  suggested links for the canvas's resources, and one key set in several environments from the
  overview (one change each, a request where protected), and each environment's activity (its
  changes, reads, requests and syncs' pushes as one timeline, by key);
- finding a key across every project the caller may read (`roll secrets find`, the dashboard's
  "Find a key"), for rotating an organisation-wide key;
- exports as a Docker `--env-file` and a Kubernetes Secret manifest, next to dotenv, shell, JSON and
  YAML; `roll secrets render [--watch --exec]` fills `${KEY}` in a config file and keeps it current;
  `roll secrets check` compares an environment with a `.env.example`;
- the fixes from three security reviews and a phone-width pass;
- every route checked to be in the HTTP table (`every_route_is_in_the_http_contract`), which
  roll-access's catalogue is checked against.

Then change policies per folder (#53), as Infisical's approval policies on secret paths.

A ninth independent review (2026-11-14, of `roll run`'s masking and the eighth review's fixes)
found no high-severity issue; it found a held tail flushed on a timer (a block-buffered program
pausing mid-value leaked it in halves), masking on by default for data written to files and pipes,
background processes holding roll open, `--watch` dropping SIGTERM, a SIGINT judged by stdin (#54),
a folder's admin counting toward a protected environment's own gate and an import guard outside its
transaction (#53), a Vault refusal told by an error's text (#52), and a write during a watch's
re-read going unnoticed (#49): all fixed and checked live, tested where a test guards behaviour.
Since then a values answer carries the folder's digest, taken just before its read, and `--watch`
compares from those answers, which closes the last window (#49).
Every stacked pull request's API tests (#49, #50, #51, #53, #55, #57) also pass on Postgres, and
#49 adds **Copy reference** to a key's menu (`roll://ENV[/folder]/KEY`, as 1Password's). Every
stacked pull request is mergeable, and #20 is level with `main`.
Then roll secrets for VS Code (#58): hovers and warnings where code reads a variable, names
completed, and `.env` values moved into roll as `roll://` references (checked in code-server).
Then `roll completions` and direnv documented (#59).
Docker builds (BuildKit secrets) and Compose are documented and checked. Then a server's
credential under a name frameworks put in the browser bundle (`NEXT_PUBLIC_`, `VITE_`…) is
flagged on write and in health (#60). Measured again (9,900 keys, alternating with #20): health
is unchanged by #60 and stays under the grid; a values answer takes its digest only when a watch
asks (`digest=1`, #49), since that costs about a read.
Then reach (#61): for a folder or key, the tokens and identities that reach it, whether untrusted
code can, where it flows (syncs, shares, imports), and who read it in 30 days.

A tenth independent review (2026-11-14, of ESO, renewing logins, pinned keys and the ninth review's
fixes) found no high-severity issue; it found ESO writing an unresolved key as an empty value and
taking a query through its key (#55: `strict=1`, `urlquery`, checked live on k3s), stdout unmasked in
Jenkins, Buildkite, pods and units and a JSON value's secret fields (#54), a login with no timeout
that dropped a working token and ignored 401s (#56), and no way to rotate pinned keys in place
(#57): all fixed. roll MCP has `secrets_reach` and `secrets_folder_policies` tools for #61 and #53.

An eleventh independent review (2026-11-14, of VS Code, completions, browser-bundle names, reach and
the tenth review's fixes) found two high-severity issues in #58, both fixed: "Move to roll" misread
multi-line and commented `.env` entries (it now reads them as the CLI does and replaces the whole
entry), and a repository's settings could send the token elsewhere (`roll.apiUrl` and
`roll.project` come from your own settings only). It also found masking that changed data (#54:
stdout is masked only in CI and never into a file; `ROLL_MASK=1` for pods and units), re-keyed
identities outliving their re-keyer (#57), readers missed through imports and previews (#61), a
kind of credential shown to read-only callers and references not judged (#60), a stalled renewal
(#56) and a refused strict read keeping its leases (#55): all fixed.

A twelfth independent review (2026-11-14, of the eleventh review's fixes) found no high-severity
issue; it found a login racing a key replacement could still get a token (#57: the login's write
checks the keys it verified), Jenkins' file log unmasked (#54: documented, `ROLL_MASK=1`, since a
file can't be told from a dump), late logins and late 401s overwriting fresh tokens (#56), reach
looking one step away and at unshared importers (#61), a write's warning naming a credential's
kind without reveal (#60), and `.env` corner cases and a repository choosing the environment (#58):
all fixed.

A thirteenth review (2026-11-14, narrow: the twelfth review's fixes) found reach naming another
project's internal environments and walking past where reads go (#61: one hop into a shared
project, named only as a project, capped at 256 folders), reference warnings shown without reveal
(#20), `.env` files over roll's limits (#58) and a background login outliving a 401 (#56): all
fixed. The pinned-keys, relogin and masking fixes it checked were correct.
Reach measured at its cap (300 importing folders): 5–7 ms on SQLite and 120–150 ms on Postgres, once
the audit is read per project rather than per folder (#61).

Then (2026-11-14, latest): `roll run` masks values in what the command prints when it isn't a
terminal (#54), as 1Password's `op run` and GitHub Actions do; pulling into Kubernetes with External
Secrets Operator (#55: its webhook provider, checked against ESO 2.15 on k3s) and
`values?dynamic=false` for readers that can't renew a lease. #50, #51 and #53 merge cleanly
together, and the merged tree passes roll-secrets', rolld's auth and the dashboard's tests. #52's
import dialog names Vault trees and AWS (screenshots on #52). `roll secrets kubernetes` and the
Export menu print ESO's manifests with a fresh token (#55), and a workload identity's login renews
itself (#56), so a pod running `roll run --watch` needs no stored token, as with Vault's Kubernetes
auth; and identities pin their issuer's keys (#57), so clusters roll can't reach (k3s, kind,
private EKS) log pods in too (checked on k3s, with #56: a 5-minute login renewed by itself).
`roll run`'s masking was measured and made 5x faster (#54: 330 MB/s with 300 values and a 3 KB
key).

An eighth independent review (2026-11-14, of moving in, change policies per folder and the
seventh review's fixes) found no high-severity issue; it found folder gates a reviewer, a
promotion, an import or a folder delete could get around, apply checking the gates outside its
transaction, backups without folder policies (#53), Vault walks that took any error for an empty
folder and had no bound, colliding AWS keys (#52), and a `--watch` that restarted on every poll
after its references changed (#49): all fixed, the Vault and AWS ones checked live. Screenshots
of folder policies and request gates are on #53.

A seventh independent review (2026-11-14, of RabbitMQ, the OpenSearch names and the sixth
review's fixes) found no high-severity issue; it found a RabbitMQ template copied in part (an
exchange left open), `render --watch` rendering twice, throttled OCSP answers marked cacheable,
repeated flavor lookups, and the short public-suffix list: fixed, or documented for the last.
Moving in from Vault trees and AWS Secrets Manager is #52 (checked against Vault 1.20 and
LocalStack).

Then RabbitMQ outside roll (#39, merged up into #41 and #42; checked live against RabbitMQ 4) and
OpenSearch clusters' fields named as their clients read them (#51).

A sixth independent review (2026-11-14, of `roll://` references, check-and-set, OCSP, OpenSearch
links and the grant fix) found no high-severity issue; it found an OCSP route an anonymous caller
could make sign and cache per request, references whose leases were renewed at the wrong project,
check-and-set dropped on protected environments, and smaller ones (a provider asked before the
project check, a project name two owners share, render --watch, env-file errors, restore names,
public suffixes): all fixed, OCSP re-checked live. The project's tokens now read rules naming it by
id and show key-scoped ones (#30).

Later: the grid sends check-and-set too (#50), OCSP for project CAs (#44: checked with `openssl
ocsp`), search links on OpenSearch clusters (#51, agreed with the search thread), and a fix from roll
MCP's review on #30 (a grant naming the project by id reaches it inside roll secrets too).

Then (2026-11-14, latest): `roll://` references in files (#49: `roll run --env-file`, `render`) and
check-and-set writes (#50: `if_version`, the dashboard's editor), each its own pull request on #20.

A fifth independent review (2026-11-14, of host and user SSH certificates, ClickHouse,
certificates ending, `--rotate-due` and the fourth review's fixes) found no high-severity issue; it
found a CLI that would upload a private key given its path, SSH CAs that could claim a top-level
domain, best-effort signing audits, a stale-CRL race, ClickHouse's kill-then-drop order, a
known_hosts order and `--rotate-due --json` that didn't rotate: all fixed. Screenshots of the new
surfaces are on #44, #45 and #48.

Later still: SSH user certificates for keys people keep (#45: `…/sign-user`, `roll ssh --key`,
checked with an agent-held key against a real `sshd`) and `roll secrets rotations --rotate-due`
(#48).

Then (2026-11-14, latest): certificates ending as health findings (#44: `certificate_expiring`)
and ClickHouse outside roll (#39, merged up into #41 and #42: its HTTPS interface, `sha256_hash`
passwords, checked live against ClickHouse 25.8).

A fourth independent review (2026-11-14, of the rotations overview, transit signing, HMAC and
brought keys, CSR signing, revocation and the CRL, SQL Server) found no high-severity issue; it
found an ended SQL Server lease whose login could stay usable, generated passwords SQL Server's
policy refuses, deleted CAs undoing their revocations, a public CRL signed per request, P-384 CSRs
mislabelled, unrevocable serials, a batch failed by one retired version and a restore that forgot
brought keys: all fixed, tested where a test guards behaviour, and checked live (SQL Server 2022,
OpenSSL). Then SSH host certificates (#45, checked against a real `sshd`).

Built on 2026-11-14 (later), again without a merge: revoking certificates (#44: a list of what a
CA signed, `…/revoke`, revocation when a lease ends, a public CRL every certificate names, checked
with `openssl verify -crl_check`); SQL Server outside roll (#39, merged up into #41 and #42;
checked live against SQL Server 2022); bringing an encryption key (#47: Vault's `vault:v<n>:`
ciphertexts decrypt and rewrap, checked against Vault 1.20).

Built on 2026-11-14 from the last ranking, without waiting on a merge: a rotations overview (#48:
`GET …/rotations`, Health's "Managed credentials", `roll secrets rotations`); signing and HMAC
with encryption keys (#47: Ed25519 a stock library checks with the exported public key, HMAC
blind indexes, `transit(name)` in `@roll/secrets`); CSR signing (#44: `…/cas/{id}/sign`, checked
with OpenSSL's P-256 and RSA CSRs under `openssl verify -x509_strict`).

A third independent review (of #46 and #47) found four ways a sensitive value still reached a person
(older versions, change requests that add the tag, syncs and sandboxes counted as runtimes) and
guessing oracles, plus backups leaving out encryption keys: all fixed and tested. roll apps (#26)
now seals sensitive variables and redeploys when an environment's digest moves (#31 implements
it). An independent security review of #43–#45 found no cross-tenant path; it found managed
certificates that could lapse, an issuer key that a deployment-key rotation would have broken, a
fail-open decoy check and leases outliving cloud tokens, all fixed and tested. Measured again on 2026-11-14 (load about 20): values at 9,900 keys took 89–122 ms on SQLite and
155 ms on Postgres, within the noise of the Performance table; nothing to fix. Reviewed again on
2026-11-14: an independent security review of #39–#41 found racing rotations
could reset the login in use (now a claim never takes a busy role), a `#` in a password shown as
the host, Postgres connections outliving their timeout, and deleted projects leaving credentials
unrevoked (now revoked first, the rest retried by the sweeper); all fixed and tested. Earlier,
2026-11-13 (later): the Link dialog crashed on a kind that isn't a canvas
resource (a rotator, an AWS role): `KIND_ICON` only knows the workspace's. It names roll secrets'
own kinds now and falls back to a plain link icon for any it doesn't know. Earlier, 2026-11-13 (late): #39's own review found two ways a rotation could reset the
role in use (a refused `ALTER ROLE`, two environments sharing the pair); both fixed and tested.
The other threads' heads need nothing from roll secrets (MCP lists outside databases; previews
waits on #31). Earlier, on 2026-11-13 (night): the core and the stacked pull requests are level with
Doppler, Infisical, Vault and 1Password (clients, IaC, CI, Kubernetes, BYOK). The gap that's left
is Vault's signature: dynamic credentials for clouds and databases roll doesn't run. CI stays
under a minute (the new `sdk` and `terraform` jobs take 39 s and 22 s).

Ranked (twenty-ninth review, 2026-11-17 morning, against Vault, Infisical, Doppler, AWS Secrets
Manager, 1Password, Akeyless and step-ca, and the other threads' branches): first what can be built
now, then what waits on a merge or another thread. Since the twenty-eighth: #68 landed; the preview
hole is closed on both sides (#151 with previews' #160); the gateway (#166) covers every outside
engine, a second node, identity logins and revocation at once, and opens a stream in ~1 ms; MongoDB
Atlas (#173), outside search and CQL engines (#165), TOTP keys (#194) and guard scans (#169) are in
PRs; a screenshot pass fixed four dashboard bugs; the read path measured unchanged by #151. The
bottleneck is no longer building: about thirty green pull requests wait on a lock five threads share,
so landing them in batches comes first. Reading roll apps' #191 found that values from roll secrets
not tagged `sensitive` still reach an app's log; preview service logs aren't masked at all (both
asked of their threads).

On main: #20, #62, #63 (the CSI provider), #65 (conditional reads and client caches), #85
(roll-access's tokens), #74 (live links' digests), #66 (Terraform without values in state),
#67 (transit in the Go and Python clients, 2026-11-17 as 0fa832ddf), #151 (previews follow
their branches, 2026-11-17 as 48868a1e2; with roll previews' #160, fdffd596f, a preview's every
followed key, renamed or not, gets its branch's value or a blank: the hole the twenty-eighth review
found is closed, checked live), #68 (AWS through roll's issuer; roles and users edited in
place, 2026-11-17 as 3f829ca42) and #198 (plain link fields, 2026-11-17 as bc805ae41: roll apps
hides every value from roll secrets in its logs unless it's plain connection detail).
On main since 2026-11-18: #69–#73, #75–#77 and #147 (batch 1); #132, #136, #144, #165, #166, #173 and
roll redis's #375 (batch 3, 2026-11-19); #79, #81–#83, #87, #88, #92, #95,
#97, #102, #105, #110, #113, #117, #121, #124, #128, #145, #169, #194, #212, #213, #227, #229 (batch 2).

**State, 2026-11-19 18:40.** Batch 4 is on main (ba8cdc422, ci green): #248, #262, #264, #274, #276,
#279, #284, #329, #365, #370 and #392 in round 1; #303 and #367; #281; #290; then #304, #86 and #394, in
one lock turn. Main's tree after it was the combined gate's tree minus #330, exactly. The gate's three
failures came from outside the batch, and each was checked:
- redis-server's compat had a flake: green on rerun, and green on main;
- roll-cluster's Postgres suite had timing failures under load: 3/3 green alone on the tree and on main;
- `mq-amqp`'s client matrix is blocked by the server's firewall (Docker to host), like four `test:pg`
  restore tests.

Batch 5 (each gated on its own, none enqueued):
- #277: secret requests, with an `rlq_` answer token apart from the id, roll MCP's finding, at 7da58b03c;
- #357: the issuer, with no token for an untrusted preview and an emergency `rotate --now --retire`,
  at b58f4d2f8; #281 is now on main;
- #407: references resolved as their maker (`bind_ref`, `bind_ref_runtime`, `resolve_as`,
  `digest_as`), at 4ea68773a;
- #330: Store in roll (its own gate was still running at the land);
- #397: roll.toml's `[secrets]`, which the person approves;
- #430: least-privilege token defaults, the first hour, and the Syncs tab split in three;
- #432: Postgres decoy roles (on #392, now main);
- the agents-sandbox reveal check (#440).

The other threads' work that builds on these:
- search's #361 builds on #407;
- previews' #436 (`roll://` in env, approved);
- apps' git-login and `roll://` variables (on #329, then #407);
- roll MCP's value-request tools (on #277) and `secrets_verify_audit` (on #281).

roll MCP adds no cut-off tool: #304 is a person's call, since it can revoke the agent's own token.

**State, 2026-11-21 03:10.** #455 is on main (f9bb26c17, CI green): roll code's keys out of `Debug`,
and webhooks' and review apps' signing secrets sealed. Still open:
- #501 members v1: its last gate merged a main from before batch 6, so it's merging main again and
  fitting members' scoped `maker_reaches` to #520's placeholders and #513's decoys (only members who
  manage a project see them). Then #445 and #501 land as batch 7, ahead of previews' #524;
- two follow-ups from batch 6 (`fix/secrets-ca-shrink-decoy-mail`): a consumer's interception CA ends
  as soon as its bound hosts shrink (a placeholder revoked, hosts cleared, a cut-off), not only with
  the consumer, and a decoy planted from an admin's session mails that person, not the operator;
- the thirty-fourth product review (ranked below): items 1 and 3 are being fixed together in
  `fix/secrets-reveal-as-asker`, and item 2 in `fix/secrets-project-delete-window`;
- the #432 decoy-oracle fix: computes pinned by digest, and each image's pre-auth answers learned from a
  compute of that image (about 2 s per image, never waking a suspended endpoint). Its full gate is
  running.

**Ranked, 2026-11-22 05:45** (after the thirty-fourth review's items landed; built from a review of
roll apps' #603 and what gating found). The thirty-fifth cold review is running and will replace this
list. In order:

1. **A placeholder swaps only for its own consumer** (security, high; fixing in
   `fix/secrets-placeholder-consumer`). `Secrets::substitute` checked a placeholder's maker, binding,
   host and liveness, but not who was asking, so a leaked `rlph_` could be swapped through another
   tenant's proxy (apps' closed environments, fork previews). The proxy passes its interception CA's
   consumer and a mismatch is refused with an alert (`WrongConsumer`).
2. **A reference never smuggles a bound key's value** (security, medium; same PR). In a placeholders
   read, `AUTH="Bearer ${STRIPE_KEY}"` resolved the real value. Such a key is withheld with a problem
   naming the bound key.
3. **The maker-refusal fallback reads bound keys** (security, low; same PR). rolld's apps fallback
   decrypted and audited the host-bound keys it then withheld, and a binding added in between leaked
   once. A read mode that leaves bound keys out before decrypting.
4. **The stampede after a change** (performance, M; measuring in `perf/secrets-change-stampede`). The
   first digest after a write per polling identity times 1,000 pods; a fix only if it spikes.
5. **Members v1.1** (completeness, L). The design is `docs/members-v1-1.md` (#662).
   - Phase 1: groups and SCIM `Groups`, building on option (a) in `feature/members-groups`.
   - Phase 2: time-boxed elevation, waiting on the user's D13, D14 and D16.
6. **Sandbox copies are frozen at create** (UX/security, M). A rotated value doesn't reach an agents
   sandbox until it's recreated, and agent37 can't drop keys, so it refuses to start once its copier
   loses access. Deliver env over the relay link at each start.
7. **A `kind` on Values' linked fields** (integration, S). roll apps' branch environments drop every
   linked variable, failing closed, because a linked field doesn't say which resource it came from.
   With a `kind`, they'd drop only Postgres and Redis.
8. **Test-infrastructure leftovers** (S):
   - `scripts/agents-e2e.mjs` still picks a port and releases it before rolld binds (roll MCP owns
     `test-mcp-sweep.sh`'s);
   - agent-host's `pi_compaction` fails in the shared gate package set, because search's crates turn
     on serde_json's `float_roundtrip` through rolld.
9. **A local agent outside Lambda** (UX, S–M): the Lambda extension's surface as a sidecar.
10. **The root of trust beyond AWS KMS, and FIPS** (L; the user's call).

Other threads, from the #603 review: roll apps' renewal and restart fixes (H1–H4, M1) in
`feature/roll-apps-closed-renewal`; search's sealing without a key (item 5) in
`fix/search-security-1120`.

**State, 2026-11-22 05:05.** Every item of the thirty-fourth review that roll secrets owns is on main, with batch 7 (members) and its follow-ups:
- **Items 1 and 3: landed**, #621 (658cecf0e). apps' reveal and shell read roll secrets as the asker
  (any `from_secrets` key that doesn't resolve for them is a 403, no partial answer; a bound `roll://`
  needs reveal on its own folder), and an agents sandbox re-checks its copier's reach on each start,
  starting without the copied values when refused.
- **Item 2: landed**, #585 (a2e1d8b2f), after an independent review (1 high, 5 medium, all fixed). A
  workspace project's delete asks roll secrets first (403 unless a secrets admin; 409
  `project_holds_secrets` until `?confirm=`). Its secrets are kept for a window (7 days by default,
  `ROLL_SECRETS_DELETE_WINDOW_DAYS`), unreadable and recoverable (`POST …/recover`, `roll secrets
  recover`, the dashboard's "Recently deleted"), then purged after a signed closing digest. ACME,
  interception CAs, gateways and workload grants all stop at the delete, and members and homes come
  back on recovery.
- **Item 4: landed**, #628 (8a02a23b8). A binding names its placement (a header template or a query
  parameter; untrusted bindings must), the filter swaps only there, and `proxy::Scrub` looks for the
  swapped values (plain, base64, percent-encoded, across chunks) in the response. Responses are scrubbed
  once previews' #630 wires `Scrub` into `roll-intercept`; until then rolld's adapter drops it.
- **Item 5:**
  - previews: done, #581 (4c575f044). The rules' pasted values, a preview's own variables and the
    screenshot links' key are sealed. Without a key a pasted value is refused, and the signing key
    lives in memory. An upgraded database keeps nothing in its file or WAL;
  - search: `fix/search-security-1120` and #318;
  - roll code: done, #627 (4af6bb3b5). Webhooks' and review apps' URLs are sealed, nothing is made
    without `ROLL_SECRET_KEY`, and an upgraded database keeps no clear URL or secret.
- **Item 6: phase 1 built** (groups and SCIM `Groups`, D10–D12 and D18 as option (a)); elevation is
  still designed only, in [members-v1-1.md](members-v1-1.md). Groups hold
  viewer, developer or admin roles on projects (never owner), and roles add up, read in one query
  with the session grant. SCIM `Groups` is opt-in per connection. A member's time-boxed elevation is
  a roll-access `ELEVATE` approval with the two-person rule. It lapses at `until` with nothing to
  revoke, and it never counts for deciding for others (reviews, accepts, approvers, members,
  tokens, decoys). Its open decisions are D10–D18.
- **Batch 6's follow-ups: landed**, #582 (32dd78392). A consumer's CAs end as soon as it loses a host;
  `maker_unreachable` (403) when a placeholder's or a chosen reference's maker no longer reaches it;
  a decoy planted from a session mails that person.
- **The #432 decoy oracle:** fixed, #575 (8e16604f2). Compute images are pinned by digest, and each
  image's pre-auth answers are learned from a compute of that image, ahead of time at start, so no
  decoy login waits and none answers with bytes the compute wouldn't.
- **Members (#501): landed** as 991d98225 (batch 7, 2026-11-21 22:06), carrying #445's design docs.
  Projects now have members with four roles, session grants and invites, and what a member made runs
  at their current rights, scoped to what it does.
- **Item 8** (placeholders had no consumer on main): done. Previews' #535 (a06876bd1) swaps them in
  `crates/roll-intercept`, shared with apps, and is checked end to end against a TLS echo host
  (`scripts/preview-intercept.sh`). The echo step flips to expect a 502 once item 4's scrub lands.
- **Found while gating: fixed**, #596 (518aa3188). rolld's test binaries raced each other for ports
  (`free_port` only avoided repeats within one process; four gates hit it on 2026-11-21). rolld now
  binds port 0 and writes its real addresses to `--addr-file`, and its tests read that file.

**Ranked, 2026-11-21 03:40** (the thirty-fourth product review, cold, on main f9bb26c17, against
Vault/OpenBao, Infisical, Doppler, AWS, 1Password, Akeyless, Bitwarden SM, GitGuardian, Google Secret
Manager and Azure Key Vault). The store is still level with or ahead of the category, and a cold read
of the newest seams (placeholders, the interception CA, `bind_ref`/`resolve_as`, validity checks)
found them sound. What's left is at the edges:

1. **roll apps' reveal and shell show other environments' values** (security, high, S–M; fixing in
   `fix/secrets-reveal-as-asker`):
   - `…/variables/values`, `…/shell` and the other `check_secret_reveal` routes ask only `Reveal` at
     `(project, env, "/")` (`rolld/src/secrets.rs` `ForApps::may_reveal`);
   - what they show is the service's runtime read, which follows bases, imports and
     `${production.X}`, so a person who may reveal only staging sees production through apps;
   - members (#501) widen it: they hold reveal on single environments;
   - the fix: answer as the asker (any `from_secrets` key that doesn't resolve for them is a 403), and
     a bound `roll://` variable needs reveal on its own folder.
2. **Deleting a workspace project erases its secrets, history, encryption keys and audit at once**
   (security and data loss, M; fixing in `fix/secrets-project-delete-window`):
   - workspace `delete` is enough: `on_delete` → `forget_project` deletes everything in one write;
   - no protected-environment confirm, no transit-key name, no recovery window, nothing audited;
   - the dashboard says "only the project and its canvas go";
   - AWS waits 7–30 days and Azure keeps deletes 7–90 days;
   - the fix:
     - a veto hook (`Workspace::before_delete`): refuse while a protected environment or transit
       key exists, unless a secrets admin confirms;
     - a 7-day recovery window, after which a signed closing digest goes to the sinks before the
       purge;
     - the delete audited, and the dialog saying what goes.
3. **The agents sandbox keeps copied values after their copier loses access** (security, S; fixing
   in `fix/secrets-reveal-as-asker`): #440 checks reveal at copy time, then seals the values and hands
   them out on every start. The fix: store `{project, environment, by}` and resolve as the maker on
   each start.
4. **A placeholder may ride in any header, and responses aren't scrubbed** (security, S; the
   mechanism is confirmed, an echoing host isn't; fixing in `fix/secrets-placeholder-placement-scrub`):
   - a placement is required (the dashboard and CLI default to `Authorization: Bearer {}`), and
     untrusted bindings need one;
   - the proxy contract adds a bounded scrub of the swapped value (plain, base64, URL-encoded), as
     `roll run`'s masking does.
5. **Credentials other products keep in the clear, or in the clear when unsealed** (with their
   threads):
   - previews' rule variables in `settings.json` and the screenshot-link key;
   - roll code's webhook URLs, and signing secrets falling back to the clear without
     `ROLL_SECRET_KEY`;
   - search's remote, snapshot and connector credentials on a node without a sealer;
   - each is sealed, and refused rather than stored in the clear.
6. **People: groups, SCIM groups and time-boxed elevation** (completeness, L; members v1.1, #445's
   "later"): IdP groups as role holders, SCIM `Groups`, and a person's time-boxed role request through
   roll-access's approvals with the two-person rule.
7. **The stampede after a change** (performance, M; `perf/secrets-change-stampede`): measured, it
   spiked. For 1,000 identities on one folder of 9,900 keys, the first digest after a one-key write
   cost 75 CPU-seconds on SQLite and 73 on Postgres (rolld plus the database), about 73–75 ms per
   identity at any count. Each identity's read of its values then cost another 213–218 ms. Now a
   node computes the first digest once for every reader with the same answers: 0.4 and 1.8
   CPU-seconds, 0.1 and 0.6 s wall ("Performance"). The reads are what's left (~190 CPU-seconds per
   change at 1,000 pods), bound by secrets' 4 connections, and they are per reader by design.
8. **Placeholders have no consumer on main yet** (integration): previews' #535 is first; then apps'
   egress and the agents sandbox's proxy. Add one end-to-end swap test through the first real proxy,
   with item 4's scrub.
9. **A local agent outside Lambda** (UX, S–M): `roll secrets agent`, the Lambda extension's surface as
   a sidecar (a self-renewing workload login, an SSRF header, conditional reads), as AWS's Workload
   Credentials Provider does.
10. **Leaks outside your own repos, and credentials in other vaults** (completeness, L, low): public
    monitoring and a metadata-only inventory of other clouds' secrets, as GitGuardian does.
11. **Test gaps:** items 1, 2, 3 and 8 each lack the one test that guards them.
12. **The root of trust beyond AWS KMS, and FIPS** (L; the user's call, R4/R13).

Checked and sound: apps' git login, `roll://` variables, sealed registry logins, drains and tokens;
search's #361, #134 and #485; roll MCP's #572 and #573; #455's sealed signing secrets; storage's
replication `roll://` (while setting a target stays operator-only); placeholders' issue and swap
re-checking the reader, the maker, the binding, tags and references on every use.

**State, 2026-11-21 02:52.** Batch 6 is on main (802935600, CI green, exactly the gated tree), in three
rounds:
1. #499 claims, #511 batched writes, #487 validity checks, #513 decoys session-only, #467 decoy dashboard,
   #494 first hour;
2. #517 interception CA, #493 decoy where;
3. #520 placeholders, wired to #517.

Still open:
- #501 members v1: its final gate on the main-merged tree;
- #455: cleared, lands in a gap;
- the #432 decoy-oracle fix: building.

**Found 2026-11-21 02:20: a decoy oracle on main (#432).**
- **Cause:** computes run the unpinned `postgres:{v}-alpine`, which moved past the 18.6 error text #432
  ported. A real compute now says `L816` where a decoy says `L791`, so a malformed startup packet tells a
  decoy role from a real login.
- **Fix, building (`fix/pg-decoys-version-oracle`):**
  - pin compute images by digest;
  - take the decoy's pre-auth bytes from the compute's real version.

**State, 2026-11-20 23:00.**
- **Batch 6:** per-PR gates green so far: #487, #499 (its Terraform step re-run on Go 1.25), #511, #513,
  #517, #520, and the #520 and #493 prepared merges. #493 is gating; the combined gate comes next.
- **#455:** cleared at da336d428. SQLite passed 923/0, and Postgres' failures were load flakes: code-sql
  untouched, the rest 2/2 alone. It lands in a free gap or with batch 7.
- **#501:** its re-review fixes are on a seventh gate.
- **#546:** AGENTS.md now carries the reference and issuer rules for other products.

**State, 2026-11-20 16:55.** Batch 5 is on main (8b20ce290, CI green, exactly the gated tree):
#407, #430, #440, #451; #277, #397, #432, #488; #357, #330; #465, #514, in four rounds.

Batch 6, each gated green, none enqueued:
- #499 claims;
- #511 batched writes;
- #494 the first hour;
- #487 validity checks;
- #513 decoys session-only;
- #520 placeholders;
- #517 interception CA;
- #467 then #493, the Postgres decoy dashboard and decoy where, now on main's #432.

#501 (members v1): the re-review closed most findings. Two are being fixed:
- things made through a person's token (shares, exports, leases) outlived their removal;
- registrations stopped when the token that made them expired.

Kubernetes, GitHub App and Snowflake also gain the maker check. #501 lands with #445 after that, ahead of
previews' #524. #455 waits for a full
`--docker` run at low load.

**Ranked, 2026-11-20 04:30** (the thirty-third product review, cold, after batch 4 and #475). The store
is still level with or ahead of the category. The gaps are at the new features' seams.

1. **What a person made keeps their old rights after a demotion** (security, S; fixing in
   `feature/roll-members`):
   - `maker_reaches` asked only `Read` on the project, so a demoted admin's backup schedule kept
     exporting every value, and their identities, gateways and ACME kept running;
   - the fix: the action and scope each exercises, and identities capped by their maker's current
     grant, as `Within` caps tokens.
2. **Placeholders' seams** (security, M; all fixed in #520, CI green; the swap 45–69 ms → 0.08 ms):
   - refuse wildcards under shared-hosting suffixes (`*.vercel.app`);
   - sensitive keys only by an opt-in per binding;
   - the person behind an in-process consumer re-checked;
   - reach lists placeholders and a cut-off ends them;
   - alerts limited per placeholder;
   - no placeholder for a key holding a reference;
   - `substitute` reads one key, cached with #248's invalidation, measured.
3. **A proxy that can swap** (L; waits on previews, apps and agents): apps' egress is `CONNECT`
   tunnels and never sees headers. roll secrets' half: a short-lived interception CA per consumer from
   the project's PKI, name-constrained to the bound hosts. Previews first (the strictest egress).
   roll secrets' half is #517 (gated green):
   - a self-signed CA per consumer, with critical name constraints to the bound hosts only;
   - the key in memory only, with no HTTP route;
   - at most 24 h, revoked when the consumer ends;
   - `covers`/`leaf` helpers and a five-step proxy contract.

   After placeholders lands, it implements `BoundHosts` and ends the CAs with the consumer.
4. **Validity checks without tripping canaries** (M; #487, gated green: AWS accounts read offline, canary
   accounts never tried, live AWS only by operator opt-in; roll tokens all answer alike):
   - AWS: the account read from the key id offline, known canary accounts skipped, a live call only by
     opt-in;
   - roll's own tokens are looked up, never used, and decoys aren't findings.
5. **The first hour's remaining dead ends** (S): the quick start's code used `production` with a
   staging-only token, and step 2 assumed a project the CLI couldn't make (both fixed here). Still to do:
   - the empty states lack the install line (`lib/install-line.ts`);
   - `secrets-page.tsx:63`'s "no such project" has no link anywhere.

   #494 (CI green): the install line, a no-such-project page with ways out (shared with the canvas),
   links from empty states, Try again on load errors. After #430 (one conflict in `ui.tsx`).
6. **Workload identities match nested and list claims** (S; #499, gated green: JSON-pointer keys in
   `claims`, lists match on any element through a pointer only (a plain name stays string-only, so
   nothing made before widens), one shared `roll_oidc::check_identity`):
   `roll-oidc`'s `Jwt::str` reads top-level strings only, so Keycloak's `realm_access.roles` and
   Entra's `groups` can't be matched. Doppler and Vault both take JSON pointers and lists.
7. **Big changes on Postgres** (performance, M): 9,900 keys in one change took 11.7 s against 0.5 s on
   SQLite, about one round trip per row. Batch the rows in `write.rs` and add the case to `bench`.
   #511 (CI green): rows read up front and written in one pipeline of 128-row statements on
   Postgres; 9,900 new keys 11 s → 1.1 s (49,529 → 236 statements), SQLite unchanged.
8. **Test gaps** (S):
   - demotion, not removal, stopping syncs, #407 bindings, placeholders and schedules;
   - #357's "one node rotates" with two nodes: #514 (on #357), no race found on SQLite or Postgres,
     and it catches one when `rotate`'s guard is removed;
   - placeholders' wildcard and alert limits.
9. **Integration:** previews to embed `proxy::filter` first; MCP's `secrets_audit` (#479); apps' #474
   and search's #361 resolve as the runtime until #407 lands (known).

10. **Decoys only to a signed-in session or the operator** (security, S; #513, CI green: no plant
    audit row, reminders treat decoys as any key, decoy notices only to a URL a session set): roll MCP found an admin's agent, or a leaked admin token, could
    read `Secret.decoy` and skip the decoys, which defeats the tripwire for exactly who it's meant to
    catch. Every token caller gets answers identical to a normal key's (list, get, Health, audit), and
    planting a decoy needs a session or the operator.

Batch 5 conflicts with main again after #475 (#357, #465, #277, #432); it's being re-levelled.

**Ranked, 2026-11-19 20:45** (the thirty-second review's list as it stands, plus what today's
work found). First what can be built now:

1. **A key of its own for audit digests** (security, M; on #357 and #281). The issuer's key signs
   cloud federation, apps' instance tokens and #281's hourly digests. One leak forges all three, and
   since #357's emergency rotation, digests signed by a pulled key still verify (their only other
   protection is the chain head's signature under `ROLL_SECRET_KEY`). CloudTrail signs digests with
   keys of their own. #465 (on #357, gated green): an Ed25519 digest key with its own JWKS and rotation;
   pulled keys' digests are refused unless a later good digest covers them; old digests are `legacy`.
2. **Validity checks for found credentials** (M; #303 on main; GitGuardian's validity checks). A
   `secret_unstored` notice or a scan finding says whether the credential is live, checked once,
   bounded and audited. AWS uses `sts:GetCallerIdentity` signed with the found pair, GitHub `GET /user`,
   Stripe `GET /v1/balance` and Slack `auth.test`; each goes through `roll_net::PublicOnly` with no
   redirects, and the request carries nothing but the credential. A live one ranks first and offers
   rotate-on-leak where roll has a rotator for its kind. Opt-in per project, since it contacts the
   provider. Building: `feature/roll-secrets-validity`.
3. **Postgres decoys in the dashboard** (S; #432): the "Add a decoy" dialog offers only `rlt`. #467 (on #432):
   the dialog offers a Postgres login with a database picker. Follow-up: name the endpoint in the
   badge and Health finding (the server's detail).
4. **Members v1** (building, `feature/roll-members` on #445; decisions D1–D9 with the user, (a) for now).
5. **Use without seeing** (building, `feature/roll-secrets-placeholders`): host-bound keys,
   `rlph_` placeholders, `substitute`, and a filter that previews', apps' and the agents sandbox's
   proxies embed.
6. **The audit chain under concurrency, and a sealed-start rolld test** (#475, on main 2026-11-20 as
   56f87f031, alone before batch 5). The measurement found main's #281 chain collapsing under concurrent readers:
   - 5,000–72,000 serialization retries per 10 s;
   - reads 6–10x slower;
   - most secret changes failing;
   - reads past their 40 retries answering *without* an audit row.

   The fix batches one node's reads into one READ COMMITTED transaction (up to 256), and a new
   `code_sql::Conn::claim(key)` queues batches and changes on a per-project advisory lock, so they
   don't retry. It keeps the chain unforked. At 50+ readers it's within 2x of pre-#281. Plus a test
   booting rolld sealed.
7. **`Reference::parse` exact** (#451, gated green; batch 5): the trim bypass.
8. **roll code's secrets out of `Debug`, and its signing secrets sealed** (#455, gated).
9. **A product sync's maker can pause it** (S; #304's rule was admin for every pause; #488, gated green): pausing or resuming needs what running the kind needs (`reveal`
   for a product's kind), and resuming what a cut-off paused stays admin only.

Waiting on another thread or on a merge:
- **Batch 5:** #407, #430, #440; #277, #397, #432; #357, #330 (landed 2026-11-20, 8b20ce290); the strict
  parse joins it.
- **apps:**
  - the git login and `roll://` variables through #407, with the #399 stopgap on main;
  - queue links on #274.
- **search:** #361 on #407 and the strict parse; the cluster password sealed (`fix/search-cluster-password-sealed`).
- **previews:**
  - #436 approved;
  - preview variables kept only in roll secrets (their Next 4);
  - a proxy hook for placeholders.
- **roll MCP:** value-request tools on #277; `secrets_verify_audit` on #281.
- **The user's call:** members D1–D9, R4 (GCP KMS, Azure Key Vault, HSM), and the real-account checks.

**The thirty-second product review** (2026-11-19 morning, against Vault/OpenBao, Infisical, Doppler,
AWS, 1Password, Akeyless, Bitwarden SM and GitGuardian; open PRs and branches checked first). The store
is still level with or ahead of the category. The real gaps are elsewhere: three places where
credentials reach someone who was never checked (two on main, one in our own #357), the missing project
members, the first hour, and the other products' credential inputs. Ranked:

1. **roll apps' Git login by secret name** (on main, the #361 hole live). `PUT …/git-login {secret}`
   is apps `write`. Each fetch resolves that key from production, sensitive keys included, and sends it
   as Basic auth to the source URL's host, which the caller chose. Asked of roll apps (2026-11-19): a
   reference that is reveal-checked when set, a stored maker, and `maker_reaches` before each fetch.
   Stopgap: `deploy` instead of `write`, and no sensitive keys.
2. **#357 before it lands** (out of batch 4; fixing):
   - `ForApps::issue` gave untrusted `pv-…` previews tokens, so a fork's code got a cloud session
     through a `*` trust;
   - an emergency `rotate --now --retire KID`;
   - a separate digest key (planned).
3. **Agents' sandboxes copy an environment without the person's reveal** (on main):
   - `for_owner` only checks owner management and `counts_for_repo`;
   - the fix is to check `Caller::allows(Reveal, env)` and store the maker;
   - S, this side's `for_owner` plus the agents surface.
4. **Project members and roles for people** (R1, L): designed in #445 (`docs/members.md`). A member's
   session becomes a roll-access `session` grant built on every request; there are four built-in roles
   and resources have homes, and v1 covers workspace and secrets. It waits on the user's decisions D1–D9
   (role names, viewers seeing values, developers' defaults, admins and production, invites, homes,
   removed members' tokens, operator projects, admin accounts); the doc is written with option (a) of each.
   v1 is #501 (on #445; option (a) of every decision, each one constant in `roll-auth/src/roles.rs`),
   gated green with the demoted-maker fix. The security review said don't merge yet. Its findings,
   being fixed:
   - critical: a person's wide token could make anyone's resource its project's home and link its
     credentials;
   - high: any member, a viewer too, got previews' full powers, a shell included;
   - medium: a removed maker kept previews' team access, made things such as rotators acted on after
     removal, and homes outlived their resource;
   - low: invites and admin accounts as owners.
5. **Token defaults** (P13, S):
   - the CLI gives every environment, `reveal` and no expiry; the dashboard pre-picks production and 90
     days;
   - proposal: `--for-env` required (or the directory's setup environment, never a protected one
     without the flag), 90 days by default, and `--no-expiry` explicit;
   - the dashboard pre-picks development.
6. **The first hour after #370:**
   - create or pick a project from `setup`;
   - empty states offer `roll login <origin>`;
   - split the Syncs tab (15 panels) into Syncs, Credentials, and Keys and certificates.
7. **One `[secrets]` table, three owners:** #303's `RawSecrets` (deny unknown) must accept #397's
   keys when both land.
8. **Plaintext credentials in other products' stores:**
   - search's cluster password, webhook and review-app secrets, and preview vars;
   - `AiConfig.secret_key` derives `Debug`;
   - seal each, and write `Debug` by hand. Asked of search and previews (2026-11-19); roll code's
     share is building here (`fix/code-no-secret-debug`).
9. **`roll://` where other products take keys,** each with a reveal check when set, a maker and
   `maker_reaches`:
   - previews' variables;
   - apps' drains and on-call keys;
   - registry logins;
   - search's snapshots (#361, fixed that way) and connectors (#318: pause a branch or restore);
   - agents' endpoints, through the daemon's own login;
   - reviewer keys.
10. **Use without seeing:** a proxy that swaps a placeholder for the key, only for the key's bound host
    (Infisical Agent Vault, Akeyless SecretlessAI). L; waits on previews, apps and agents' proxies.
    roll secrets' half (host-bound keys, `rlph_` placeholders, `substitute`, a reference filter) is
    building on `feature/roll-secrets-placeholders`.
11. **Unmeasured:**
    - #281's head row under many concurrent writers on Postgres: measured, and fixed in #475 (on main);
    - #248's "1,000 pods … 0.1 core" is arithmetic, not a load run.
12. **Test gap:** rolld booting sealed (#367): no product or lease before the unseal, and every reader
    gets the key after it.

Found since: `Reference::parse` trimmed its input, so ` roll://qa/KEY` passed previews' checks as
plain text but resolved as a reference (previews' #436 review, fixed there in 7c0b10ab2). The root fix
is building: parse is exact, and a value that's a reference only once trimmed or lowercased is an error
(`fix/secrets-strict-reference`). Apps and search were told to decide "is a reference" only through it.

Doc fixes found: all made (the checks' `secrets =` line, #20's heading, the old open-PR list; #357's
"same check as `resolve`" in #357 itself).

**State, 2026-11-18 13:25.** Built today, each green and mergeable: #248 (the polling path), #262
(Terraform for batch 1's kinds), #264 (doc fixes), #274 (queue links), #276 (a split deployment key),
#277 (secret requests), #279 (queues' default-exchange permission), #281 (a tamper-evident audit log),
#284 (six more import sources), #290 (AWS IAM login), #303 (credentials roll doesn't hold yet); and
on the #132 stack, #165/#166's engines through the gateway, their `rotate-admin`, and Cassandra's
cache waited out. Ranked now:
1. **The thirty-first security review** (2026-11-18 afternoon, today's PRs read cold): one high, three
   medium, six low, all being fixed (#277 4a23eabc2: answers stored literally, a per-request attempt
   count in its row, replays refused; #303 e4be05f1c: block fails closed; #304 3b1757d45; #290 6dd730cf8: a signed
   login used once, a server ID derived from the deployment key; #262 217be1314: the rotator's `url_wo`;
   #274 e1e2a89e7: a user's URL built from parts; #248 2236e55d1: an LRU, not a clear-all; #281 78e1c7c9d: only keys whose sealed half opens under the
   deployment key sign, verify or reach the JWKS, a keyed MAC on the head, hourly digests with a
   `stale` check, `verify --file` needs `--jwks`). All the findings are fixed. High: #281's verify (and the public JWKS) trusted any key a
   database writer added; now only keys whose sealed half opens under the deployment key. Medium:
   #281's head forgeable after a tail cut (a keyed MAC and hourly digests with a staleness check);
   #277's answer `${production.X}` became a reference (stored literally); #303's block mode failed open
   when the lookup errored. Low: #290 replay and a shared default server ID, #262's rotator URL in state,
   #274's ignored URL setters, #281's offline verify, #277's limiter reset, #248's cache clear-all.
   Sound: #276, #279, #284 (one stderr note).
2. **Batch 2 landed** (2026-11-18, one lock turn, main 49a6f1d8c): 24 PRs in four queue rounds, #79–#229,
   #81–#213, #92–#212, #117–#128; main's tree after each round was exactly the simulated one, and
   after the last the exact tree re-gated on the day's main (3feff202b). Batch 3 is ready (2026-11-18
   evening): #132; #136 + #165; #173; #166; #144 in five queue rounds, levelled, each gated, the
   combined tree gated on main c59fca59c with the live outside-databases check (`batch-3.txt`,
   `batch3-round.sh`). **Batch 3 landed** (2026-11-19 02:56–04:07, one lock turn): #132; #136 + #165;
   #173; #166; #144 (main cd65c5fcb = the gated tree plus #375), with roll redis's auth-bypass fix #375
   ahead of it in the same turn. Batch 4 (landed 2026-11-19 18:41; this was its plan at 04:15): today's
   PRs (#248 #262 #264 #274 #276 #277 #279 #281 #284 #290 #303 #304 #329 #330, the issuer work) and
   #86 (`batch-4-notes.txt`).
3. **R2, cut off everything that reaches a folder** (#304): tokens through roll-access's bulk revoke,
   identities disabled, leases ended, shares and exports cut, syncs paused, an optional freeze (423).
   Fixed (3b1757d45): a project admin could revoke the operator's all-projects tokens (a cross-project
   denial of service); now only grants whose every rule names this project are revoked, the rest are
   listed as `skipped` ("the operator revokes it"); the operator and roll admins revoke all.
4. **The dashboard's "Store in roll"** for #303's notices (#330, on #303): roll reads the credential
   from the change's own file and stores it in the project trusted for the repo (a writer on the repo
   with `write` on the folder; never overwrites, never returns the value); it found #303 naming the
   wrong line past blank context (fixed on both). And **R5, `roll://`
   wherever another roll product takes a key** (#329): `Secrets::resolve_for(resource, roll://…)`, the
   project from the resource's trusted canvas (a reference may only name that one), read as that
   project's runtime (an untrusted ephemeral environment never reaches a protected one; dynamic
   credentials refused), audited as the resource; `digest_for` to notice a rotation. Storage's
   replication targets take references first (resolved per client, rebuilt when the digest moves;
   operator-only to set, for now); `ResourceRef::untrusted()` (04b3e7ddb) narrows a branch or copy to
   an untrusted read (no protected environment, no sensitive key; the digest refuses the same).
   Next: let whoever may `reveal` the key set the reference, then
   search's snapshot repositories, the reviewer's provider keys and the gateway's upstreams, each
   with its thread.
4b. **roll's issuer for the other products** (#357, on #281; asked by roll apps): an in-process
   `Secrets::issue(subject, aud, ttl)` for apps' per-instance workload tokens (`roll-apps:<project>:<service>:<env>`,
   Vercel's OIDC federation), scheduled key rotation (publish ahead, retire after the last token
   expires), and secrets' own workload logins trusting roll's issuer for apps' subjects; one issuer,
   never a second one. Built: 90-day rotation (published 2 days ahead, old key kept 2 h after the
   switch, retired keys kept sealed so old audit digests still verify), one audit row per subject,
   audience and hour; `Secrets::issue` refuses an untrusted preview environment and one the project
   doesn't have (#357's fix).
5. **A sealed start for the deployment key** (#367, on #276): `ROLL_SECRET_KEY_SEALED=<split>:<threshold>`
   starts rolld with only `POST /v1/secrets/unseal` up; K shares from the split, checked against the
   store's key id, start every product with the key in memory (all eight readers take it as a value);
   10 shares a minute per address, 5 failed sets an hour per split (durable); `roll secrets unseal
   --node …` for a fleet, each node unsealing itself. The thirty-second security
   review (2026-11-18 evening): one high, two medium, four low, all being fixed. High: #304's freeze
   let roll's own products through (every in-process reader counts as the folder's admin), so a
   frozen folder still fed previews, checks and apps; only people, the operator and roll-access
   grants pass now (#304 14e7e55ab: a private `frozen` flag only the operator's, a person's and a
   token's constructors set; tested for apps' deploys and untrusted checks). Medium: #281's old head replayed after a cut (4b4fe4033: the sweeper signs a
   `gap {after, since}` digest when the chain's newest digest is stale or isn't the head's; verify
   reports it from then on); #277's
   replay refusal beaten by changing the box's `v`. Low: #330 storing an outsider's credential, #290's
   duplicated `Signature=`, #329's source bucket choosing the reference's project (and its refusal
   text an oracle), #248's per-reader eviction. Sound: #303's fixes, #274, #262, #281's key provenance.
5b. **The thirty-first product review** (2026-11-18 night): the store is level with or ahead of the
   category; what's left is the first ten minutes, two test gaps and three products' own credential
   copies. Ranked:
   - P1–P4, **the first ten minutes** (#370: a saved login's URL by default, approvals printed and
     resent with `X-Roll-Approval`, the quick start and dashboard dead ends fixed): the CLI
     keeps 127.0.0.1:7070 after `roll login`; the first `roll run` waits silently on an `ask` approval
     it can't handle; the quick start has no install or login; the dashboard's commands dead-end.
     Then a committed `[secrets]` in `roll.toml` and an interactive `setup` (Doppler's `doppler.yaml`),
     designed (2026-11-19) so a repo suggests and the person approves, as direnv's `allow` (building:
     `feature/roll-secrets-repo-setup`):
     - `roll.toml` may hold `[secrets] project = "shop"`, `environment = "development"`, `path`, and
       `branches = { "release/*" = "staging" }`; never an API URL, a token or a value (the #58 lesson:
       a repository never chooses where a token goes).
     - It's only a suggestion. `roll run` uses it once the person has approved that exact table for
       that directory (`roll secrets setup` with no flags shows it and asks; the approval, with a hash
       of the table, goes in `~/.config/roll/secrets.json`, so a changed table asks again). Until then
       `roll run` says what the repo suggests and how to approve it, and uses nothing.
     - A protected environment is never taken from the file, even approved: `-e`, `ROLL_ENV` or the
       person's own setup only (a cloned repo can't route production values to code it ships).
     - Precedence: flags, then env vars, then the person's own setup, then the approved table, then
       `development` and `/`. `doctor` names which one was used.
     - `setup` in a terminal picks from the projects and environments the login can see.
   - P5 + P14 (#365): CI snippets that work on a fresh runner (the GitHub Action, or the install step
     plus `roll run`; GitLab's `id_tokens`; Azure's install step) and the write-flow component tests
     (a pasted `.env` as one change, a protected edit becoming a change request, a stale edit reloading).
   - P6, MCP tools: import, rollback (destructive), create environment, link and link targets in roll
     MCP's #353 (rollback's `bypass` left out); secret requests and cut-off when batch 4 lands; the
     development preset change (#354) was closed after roll MCP's review: `roll login` is an ordinary
     OAuth client, so a looser preset would loosen every approved agent too. The first run is fixed in
     the CLI instead (the approval link at once, then a remembered "allow from now on"); remembered
     approvals are already per environment and folder and tied to the asking client (revocable on the
     token page); roll MCP adds 7- and 30-day choices next.
   - P7–P8, **tests** (#394, on main 2026-11-19): `roll run --watch`, the six links
     to roll's own products, and a `pnpm test:secrets` gate.
     The links test found **an authentication bypass in roll redis**: `AUTH default <db>_<anything>`
     answered +OK (a `nopass` default user behind the platform-secret check), so any password, and any
     rotated-out one, logged in. Fixed in #375 (a hosted database's default user
     has no password, never `nopass`; a rotated-out secret refused at the next AUTH), landing ahead of
     batch 3 in its own lock turn.
   - P9–P11, apps' variables, search's connectors and previews' variables as `roll://` references
     (each with its thread; search's is building on #329).
   - P12 members (R1, waits); P13 a CI token's defaults (all environments, no expiry: the user's call);
     P14 a dashboard write-flow test; P15 R4 and real-account checks.
   - Inconsistent: `roll://` is also the desktop app's deep-link scheme (`roll://agents/…` parses as a
     reference; proposed: the desktop app moves to a scheme of its own, e.g. `roll-app://`, since
     `roll://ENV/KEY` references are in the CLI, VS Code, the clients and #329 already; the agents
     owner's call), `doctor` suggests `export > .env`, GitLab is listed without a snippet.
6. **R10, decoy keys** (#392, gated green; merges main after batch 4, re-gated, batch 5): a key
   holding a decoy `rlt_` token (#270), minted in process by `Access::mint_decoy`, alerting
   `decoy_used` (audit, notify URL, top health finding; at most hourly) through `Access::on_decoy`. Only
   admins see it's a decoy. A Postgres decoy role needs a login hook in pg-proxy, designed in #392's
   body. IAM users need an account;
   **R4** (GCP KMS, Azure Key Vault, HSM) and confirming #290, #284, #227, #229 on real accounts: the
   user's call.

**The thirtieth product review** (2026-11-18, against Vault/OpenBao, Infisical, Doppler, AWS, 1Password,
Akeyless, GitGuardian and Bitwarden SM, open PRs checked first) ranked these gaps; its four doc
inconsistencies are fixed in #264:
- R1. **Project members and roles for people** (L; every competitor's unit of sharing): v1 built
  (docs/members.md: workspace and secrets; "What v1 leaves out" lists the rest).
- R2. **Cut off everything that reaches a folder** (M): reach lists it but can't act; one action to
  revoke its tokens and identities, end leases and shares, pause syncs and optionally freeze reads.
  roll MCP's #267 (on main) has `Access::revoke_many(ids, why, by)` (atomic, ≤500 ids, one audit row
  per grant). Building: `feature/roll-secrets-cut-off`;
  reach passes its own grant ids, and leases, shares and syncs stay in secrets' transaction.
- R3. **Credentials roll doesn't hold yet** (#303): a landing's added lines run through
  `roll_auth::credentials` with the stored-value check; a match roll doesn't hold is a `secret_unstored`
  notice naming kind, `path:line` and the `roll secrets scan --store` command (never the value), or a
  blocker with `roll.toml` `[secrets] unstored_credentials = "block"` (admin bypass audited);
  placeholders (`example`, `fake`, `test`… parts, runs of one character) and `.roll/secrets-allow`
  (fingerprints, path globs) are skipped. `scan --store` moves one into roll and prints the env read.
  Next: the dashboard's "Store in roll" (roll reads the value from the change's blob).
- R4. **GCP KMS, Azure Key Vault and HSM keys** (M), next to AWS KMS: real accounts (the user's call).
- R5. **`roll://` wherever another roll product takes a key** (M): agent endpoints (they take `op://`),
  the gateway's upstreams, review provider keys, storage replication and search snapshot credentials.
- R6. **roll queues as a link provider** (#274): live host, port and vhost; an AMQP URL with a user
  of its own, managed or dynamic, and only the access asked for (read, write, configure). It found
  roll queues checking a default-exchange publish against `""` rather than `amq.default`, fixed
  for every protocol in one place as RabbitMQ does (#279, checked against real RabbitMQ). roll apps
  wires queue links into `RollResources` once #274 is on main: tell them when it lands.
- R7. **AWS IAM login for EC2/ECS/EKS** (#290): a signed `GetCallerIdentity` the server sends only to
  AWS's own STS hosts (URL rebuilt, body exact, `X-Roll-Server-ID` signed, ±5 min), matched against
  one role, session prefix or user; CLI, Go and Python sign from the standard credential chain
  (IRSA, ECS/Pod Identity, IMDSv2). Unconfirmed against real STS: an account (the user's call).
- R8. **A tamper-evident audit log** (#281): each row hashed onto a per-project chain in its own
  transaction (one head row, a unique seq: no forks, checked with two racing nodes), hourly digests
  signed by roll's issuer key and sent to the sinks, `audit verify` online or offline against an
  export and a saved JWKS; retention cuts only at a signed digest. ~+0.1 ms per audited write on
  SQLite, ~one round trip on Postgres with one writer. Under many readers of one project (a
  500-pod rollout) the chain alone capped reads at ~500 a second with p99s of seconds, left reads
  unaudited and failed most changes; reads are now group-committed per node and queue across nodes
  on a claim, and a change that loses once runs next holding it ("Tamper evidence", "Under load").
  Known: rows cut from the end along with the head, after the
  last delivered digest (≤1 h), aren't detectable without a sink.
- R9. **Secret requests** (#277): `roll secrets request KEY…` or "Request a value…" makes a link;
  the answerer's browser seals each value to the request's own key, roll opens it only in the write
  that stores it (a change, or a change request the requester can't approve), once, rate-limited,
  audited. Screenshots in `~/.local/share/roll-review/secrets/requests/`.
- R10. **Honeytokens** (M): decoy `rlt_` tokens are roll-access's (roll MCP's #270, on main);
  database roles and IAM users that alert on use are this side's, once those land.
- R11. **Moving in from 1Password, Bitwarden SM, Parameter Store, GCP, Azure and Akeyless** (#284):
  each through its own CLI with the user's login, bounded (500 secrets, 16 MiB, 60 s), stopping on an
  unreadable secret or a collision, `--dry-run` for every source, `--sensitive` opt-in for
  SecureStrings. Shapes from vendor docs only (Akeyless least sure): real accounts are the user's call.
- R12. **A split deployment key** (#276): `roll secrets key split/combine`, Shamir N of M in a small
  I/O-free crate (`roll-keyshares`), checksummed `rlks_` shares with a set id and a key check (a
  wrong mix is an error, never a wrong key); backup keys split the same way. Next: a Vault-style
  sealed start (`ROLL_SECRET_KEY_SEALED`, holders unseal over the API), designed for fleets. R13. **A FIPS build** (L).
  R14. **Format-preserving encryption** (M, low). R15. Clearing a copied value from the clipboard: done
  (`lib/clipboard.ts`): 90 s later, or when the page has the focus again after that (a page can
  write the clipboard only while focused). Left alone after a copy in the page, or when it reads
  back other text where the browser already lets it read (never a prompt); elsewhere it clears
  without reading, so text copied in another app in between can be wiped.

0. **Land in batches**: batch 1 landed in one lock turn (2026-11-18): #69, #70, #72, #76, #77, then
   #73, #75, #71 (main's tree afterwards was exactly the gated one), and #147 behind them, gated on
   their tree. One flake on the way (a CI checkout hung past its 2-minute limit; #71 re-queued after a
   re-simulation of the new order). Next: batch 2 the same way, prepared and gated before the next
   lock turn: ready (2026-11-18 07:20): 24 PRs in four queue rounds (`batch-2.txt`, `batch2-round.sh`),
   every one levelled with main and the combined tree gated on every step (Rust on SQLite and
   Postgres, access, CLI, dashboard, and the Go, Terraform, Python, Ansible, Ruby, Java and .NET
   clients); logged in the merge order after search's next turn, waiter `rs79-lock`. Then batch 3:
   the #132 stack in four rounds (`batch-3.txt`; #166 last, after #173), with #144, #86 and #248.
0a. **The thirtieth independent security review** (2026-11-17, tonight's PRs #132, #136, #144,
   #165, #166, #173, #194, #227, #229, read cold): no high finding; ACME's JWS, nonces, EAB and
   tls-alpn-01 verifier, the gateway's allow-list, bounds and revocation, and every PR's network
   guards held. One medium: a gateway's link could be opened with a person's session (a WebSocket
   GET has no CSRF check, and the session was checked once) — now only the gateway's own token or
   login opens it (#166). One low: an Atlas user named `.` or `..` turned the API path into the
   collection's (#173, refused now). One to confirm: ScyllaDB's audit log with a password in a CQL
   statement: answered (#165, d8d21b7c7). ScyllaDB's audit log masks a plain password, but tracing
   keeps the whole statement on both servers, so rolld now sends `HASHED PASSWORD` (bcrypt, made in
   rolld) wherever the server takes it: always on Cassandra, and for a superuser's `CREATE ROLE` on
   ScyllaDB, whose `ALTER ROLE … HASHED PASSWORD` is a server error. Checked live on both.
0c. **Azure DevOps** (#227): a sync to variable groups as secret variables, and Azure Pipelines
   logging in with its own OIDC token (one pipeline or service connection per identity), as Vault,
   Infisical and Doppler integrate. Azure never returns a secret variable's value and its update
   rewrites the whole group, so the sync sends every value on each push and refuses a group holding
   secrets it doesn't manage. Unconfirmed against a real organization (the user's call).
0e. **Four more syncs** (#229): Supabase Edge Function secrets, Cloudflare Pages variables, Azure
   App Configuration and HashiCorp Vault / OpenBao KV v2 (the gradual way off Vault), as Infisical
   syncs to each; a `refuses` hook so a kind can refuse key names (Supabase's reserved prefix).
   Merges clean with #227. Unconfirmed against the real services (the user's call).
0d. **A Ruby client** (#212), the same surface as the TypeScript, Go and Python ones, both sealed-box
   vectors opening in it, standard library only, with Rails notes. Writing it found that Python's
   and Go's `Values` printed every value and their `Client` the token (#213 fixes both).
   Transit is now in the Java (#105, 5570f5b11) and .NET (#110, 7c91476c7) clients too, its errors
   and printing checked to hold no plaintext; next, TOTP for Java, .NET and Ruby once #194 is on main.
0b. **The polling path at scale** (#248): a 304 or an unchanged `digest` at 9,900 keys now takes
   0.1 ms on SQLite and 3 ms on Postgres (was 99 and 169 ms), so 1,000 pods polling every 30 s cost
   ~0.1 core (worked out from single-request latency, not a load run), not ~5.6. A digest reads only the columns it hashes and each folder once, and each node
   keeps it while one read of the database's state (the project's change number, environments,
   imports, required keys, shared folders' projects) says the same, every permission it asked
   answers the same, and live links' generations and fingerprints hold. The first digest after a
   write is computed once for every reader with the same answers (the thirty-fourth review's item 7).
1. **Land the queue**, one at a time when the merge lock is free (the order is in "Landing"):
   four threads share it, so each gate runs before the lock is taken and only main's newest change
   is merged under it.
1a. **Measured after #151** (2026-11-17, 9,900 keys on SQLite, release, five alternating runs each way
   at load 25–68): every read's before and after ranges overlap, an ephemeral environment's values
   included (the path that loads its branch list); #151 adds one lookup per request, not per key.
1b. **A screenshot pass over the dashboard** (2026-11-17, #132, #136, #165, #166, #173): it found
   textareas one line tall (a fixed height beat `rows`; now `textareaField` everywhere, main's CA
   boxes too, on #144), cut-off labels, Active Directory's fields offered for an OpenLDAP directory
   (link targets now ask each resource for its fields), and a gateway's token refused on a server
   without sign-in (the operator now makes it, as `POST /v1/access/tokens` does). All fixed and
   carried up the stacks.
2. **Keeping the queue level with main** (done 2026-11-17 for all fifteen that conflicted, each
   pushed on its own checks; #76 now also marks syncs when a product's own route changes a
   credential, as #74 put that in `source_changed`). **Landing the stacks together where it saves a
   lock cycle** (#128 on #105, #124 on #102, #95 on
   #79, #117 on #121, #136 on #132), and the Spring integration's first CI run (#128).
3. **ACME on project CAs** (#144), as Vault's PKI and step-ca serve it: cert-manager, certbot,
   Caddy and lego get certificates from a project's CA with no roll client (lego and certbot checked
   against a local rolld). Accounts always bind an EAB key (looked up on every request, ended with
   its maker's reach); `dns-01` through public DNS, `http-01` through the guarded client, and
   pre-authorized names for clusters roll can't reach (off by default); `tls-alpn-01` and reused
   authorizations too (Let's Encrypt's behaviour cert-manager expects), and finalize re-checks the
   binding. Next on it: checking pre-authorized names through a gateway (item 6) once that's built.
4. **Active Directory, done against Samba AD** (#132): every step run against a real domain
   controller with a delegated bind account. It found AD's hour-long acceptance of a reset account's
   previous password, now closed by a throwaway reset first; logins also hand out the UPN and
   `sAMAccountName`. Left for a Windows Server: its password policies, AD CS certificates, LDAP
   signing and channel binding, replication between domain controllers (an account of the user's).
4b. **Elasticsearch, OpenSearch, Cassandra and ScyllaDB outside roll** (#165, on #132): Vault's
   database engine has them; two roles taking turns and a login per lease, each checked live
   (Elasticsearch 9.5.5, OpenSearch 3.9.0, Cassandra 5.0.9, ScyllaDB 2026.3.3). Cassandra's
   credentials cache let a dropped role in for ~1.6 s, so a lease's end sets a password nobody knows
   first. All four go through a gateway too (#166, checked against the real servers), and their admin's
   own password rotates (`rotate-admin`, #165: it fell through to Postgres's statement), waiting out
   Cassandra's ~2 s credentials cache; other schemes are refused by name. Managed rotations wait
   the same way (with an app logged in, Cassandra refused the handed-out password 12 of 12 times
   before, 0 after). Known: the cache is per node, and an ended lease's password can still log in
   for up to `credentials_validity` (documented; the servers' setting shortens it).
   Next: OpenSearch's narrower permission set, and Couchbase and Oracle (Vault has both).
4c. **MongoDB Atlas through its Admin API** (#173, on #136): Atlas refuses the user commands on
   every tier and rolls back changes made another way, so the MongoDB engine never could rotate an
   Atlas login (it now refuses Atlas hosts and points here). Users taking turns and a user per
   lease (`deleteAfterDate` as a backstop) through an organization service account, as Vault's
   Atlas plugin. Unconfirmed against a real account (the user's call).
4d. **TOTP codes from a stored seed** (#194), as Vault's TOTP
   engine and 1Password's one-time passwords: a `totp` key hands out its current code (`reveal`,
   audited, never the code in the row) to CI that logs into a 2FA-protected service; the CLI, the
   dashboard (a countdown) and the three clients.
5. **Terraform resources and MCP tools for the new kinds**. #262 (2026-11-18): rotators, audit sinks,
   GitHub Apps, AWS roles and users, cloud accounts, required keys and the KMS key, credentials
   write-only (never in plan or state, checked), and import for every registration. Then, as each lands: SaaS
   rotators, Kubernetes clusters, backup schedules, rotation windows, directories, Snowflake
   accounts, ACME bindings; the tools with roll MCP.
6. **A gateway into private networks** (#166, on #132; Infisical's Gateway, Akeyless'): a small process inside a
   VPC that dials out to roll and carries rotations, dynamic credentials, directory calls and ACME
   challenges to private addresses, so private databases need neither a public address nor
   `allow_private`, and pre-authorized ACME names can be checked after all. Its link is a
   workload identity; it carries only the conversations rolld starts, only to the hosts its own
   local allow-list names (a compromised roll can't scan the network through it), as bytes with TLS
   end to end; on a fleet its link and the calls through it run on one lease holder. Built: Postgres,
   MySQL, SQL Server, Redis, MongoDB and LDAP/AD through it, a real agent over a WebSocket in rolld's
   tests (allow-list, backpressure, revocation) and Postgres end to end; revocation takes effect at
   once (every stream open looks the token and record up, ~0.11 ms); a stream opens in ~1 ms, not
   44 (Nagle: `TCP_NODELAY` on every hop, rolld's API listener and roll-edge's included).
   ClickHouse and RabbitMQ go through it too (a hyper-util client whose connector opens the
   gateway's stream, TLS in rolld; checked by hand against real servers), `mongodb+srv://` is
   resolved by the gateway with the network's DNS and its own allow-list, and a two-node test covers
   the link following its lease, a call from the other node, the internal route's signature, and a
   drain's reconnect; a gateway logs in with a workload identity and renews with no stream lost;
   port ranges in its allow-list. Next: ACME's pre-authorized names checked through a gateway (once
   #144 and #166 are both on main).
7. **Pulumi** (#145): roll's Terraform provider through Pulumi's any-Terraform-provider package
   from a local build (no registry release), with TypeScript, Python and Go SDKs generated and an
   end-to-end `pulumi up`/`destroy` checked. Pulumi keeps every input in its state (encrypted), so
   values can't stay out of it as they do in Terraform. Next on it: a CI job, and publishing to
   the registries (public: the user's call).
8. **Access requests**: roll-access's `ask` rules already are Infisical's and 1Password's
   time-boxed requests for tokens and agents (a `reveal` held for an operator, approved once or
   remembered for 1h/8h/1d), so roll secrets builds no second system. #147 (on roll MCP's #114,
   which added `roll_auth::Approved`) records which approval let a request through, and who
   approved it, in the audit row and the activity timeline. Next: reveals in a protected environment
   needing two approvers, through roll-access's two-person policies (roll MCP is building them),
   matched to change requests' rule that an author never approves their own. People's own requests
   wait on projects having members.
9. *To check against the real services (accounts, the user's call):* #113's STS login
   (`GetWebIdentityToken`) in an AWS account, Entra's answer for removing a secret that's already
   gone (#92), #136's statements on a Snowflake account, and #173's Admin API calls on an Atlas
   project.
10. *With roll MCP:* their credential guard checks what an agent's tool call would write against
   `POST …/leaks` (only values the token may reveal; `sensitive` keys never, so it can't be an
   oracle), marked `X-Roll-Guard: 1` (#169 audits it apart). *Waits on roll MCP:* #114 (`roll-oidc`, approved here), the GitHub Action's `client-id` mode
   (their diff, reviewed here), and their `roll_machine_client` Terraform resource (their diff
   comes here first).
11. *roll search's #134* (inference keys from roll secrets): on main (e7d0389af, 2026-11-19); offered for
    services taking an `api_key` or Entra ID; Bedrock's access keys and Vertex's service account (several
    fields) are a later step. Re-reviewed and approved 2026-11-18 (a
    comment on the PR): product-made syncs need `reveal`, every push re-checks its maker, the pin is
    checked before and after `_update`. Follow-up: show "pushes as <maker>" and warn before it fails. Earlier: approved once its pin covers the endpoint's whole destination
   (`service_settings` but the key, rate limit and allocations; `task_settings` where they route).
11b. *roll search's #361* (snapshot repositories take `roll://` references; on #329): reviewed
    2026-11-19, blocked. A reference resolves as the cluster, and roll never sees who chose it. So an
    Elasticsearch admin credential (a native user or the `elastic` password, outside roll-access, alive after
    its holder leaves) can point an `s3` repository at its own endpoint with a production key as
    `access_key`. That key goes out in the SigV4 header. Asked of search: a per-cluster allowlist
    set through a `/v1/search/clusters/{id}/…` route by a caller that `Caller::allows(Reveal)` on
    each environment, with its maker stored and `maker_reaches` checked before every `resolve_for`.
    Also asked: bind the resolver to the cluster id, not its name; zeroize held values and drop them
    with the repository; give one message for protected and missing keys on branches; add a
    lost-access test through the real `ForSearch`.
12. *Waits on roll apps:* their redeploys holding `wait_digest` once #79 lands; #191's log
   redaction hiding every value that comes from roll secrets unless #198 marks it `plain`: done
   (apps' #201, a41ac171c), a URL's password hidden even in a plain value.
   *Waits on roll previews:* masking secret values in a preview service's logs and its jobs' output
   (#200 and #203, approved here: logs, job output, screenshot text, health bodies, egress names;
   their egress proxy refuses before resolving, and a fork's preview now defaults to Roll-only
   egress with a DNS server that resolves nothing outside).
13. *Waits on other threads:* a live check of OpenSearch links, roll redis and nosql keeping a
   rotated password a while, splitting the CLI's `secrets.rs` once the queue has landed.
14. *Waits on linking chat users to roll accounts:* approving change requests from Slack.
15. *Waits on products serving signed-in people:* a person's project linking their own databases,
   buckets and streams.

### Landing

**To main** (merges are approved from 2026-11-15; one thread at a time behind
`~/.local/share/roll-merge/lock`). About 50 pull requests sit on #20; the plan folds them into a
few reviewable ones and closes what they supersede:

1. **#20 → main**: merged 2026-11-15 as 1ad248420 (through main's merge queue: add a pull
   request with GraphQL's `enqueuePullRequest`, since auto-merge is off), after the full gate
   including `pnpm test:code --docker`.
2. **#62 → main**: retargeted once #20 is in. It is #31–#61 merged in order with every
   conflict resolved and seventeen independent reviews' fixes, so it lands as one squash
   (decided 2026-11-15: splitting it would redo conflict resolutions #62 already settled), and
   #31–#61 close as superseded by it (their branches stay; #35 and #59, which conflict on their
   own, are in it too). #30 closes as superseded by #64.
3. **The follow-ups, one at a time**, each a small pull request of its own: each merges main,
   is retargeted to main and lands in order — #63 (CSI provider), #65 (conditional reads),
   then #74 (live digests, after #65), #66, #67, #68, #69, #70, #71 (#70 and #71 together:
   see the merge note below), #72, #73, #75, #77 (after #75), #76, #79 (after #74 and #76).
   Pairs that touch the same lines and keep both sides: #73 with #75, #66 with #72, #65 with
   #67, #74 with #76 (`source_changed` calls `due_for_source` in its write).
4. **#64** (the landed stack on roll-access): rebuilt on main once #62 is in (#30's change and
   its two follow-up commits), not merged: its branch predates the squashes of #24 and #25.

**Merging main after a squash.** A squash leaves main without the branch's commits, so merging
main into the next branch would conflict wherever it changed the squashed lines. Once main has
squash S of tip T: check `git diff S T` is empty, merge `S^` normally, then `git merge -s ours S`,
then anything after S normally. Before `-s ours` on a follow-up, check that it contains the
squashed tip (`git merge-base --is-ancestor <tip> <follow-up>`); if not, merge the tip normally
first, or `-s ours` would silently drop the commits it lacks. The same goes for #74 after #65. No base branch is deleted
until the pull requests on it are retargeted (deleting one closes them).

Before each lands: origin/main merged, the full gate (`cargo build/test/clippy`, roll-secrets on
Postgres, `pnpm typecheck` and the dashboard's tests, the SDK suites, `pnpm test:code --docker`
where AGENTS.md asks for it), CI green, a squash titled like #18–#27, main's CI green on the
merge commit, a line in the merge log.

Merging the stack in order (2026-11-14) found what no single pull request could:

- **Customer-managed keys (#37) and the providers built beside it.** Databases outside roll (#39),
  CAs (#44) and SSH CAs (#45) opened a project's data key with the deployment key alone, so their
  links failed on a project whose key a customer's KMS wraps. They unwrap first, as rotators do.
- **`roll run`**, which four pull requests changed: the fallback (#35), references in env files
  (#49), masking (#54) and the strict read (#55) now work together. A run started from the
  fallback follows a digest no folder has, so the first answer from rolld reloads it, and leases
  are kept as their renew routes.
- **Relogin (#56) and the fallback (#35)** both changed the API client: a 401 for a workload's
  login logs in again inside `answer`, which the fallback reads through.
- **Lines three pull requests changed alike** kept only the last one's version: health's finding kinds
  lost `rotation_failing`, `revoke_failing` (#48) and `certificate_expiring` (#44), and the
  registries a forgotten project drops lost `cloud_accounts` (#43). Every pull request's added lines
  were checked against the landing branch afterwards; everything else is there or extended.
- Additive everywhere else: routes, catalogue rows, `Options` fields, types and this document.

A nineteenth independent review (2026-11-15, of #62 with main merged, #73–#79) found two
high-severity issues: two admin rotations at once could still lose the only working password
(#75: a rotation in flight holds others off for 5 minutes, a promote that misses keeps whichever
URL logs in, PATCH waits for it, and a rebuilt URL must keep its login and host) and `roll run
--watch` spinning when a long poll failed fast (#79: a failure waits the interval; the server
holds at most 25 s and 32 polls per principal; a stopped watch abandons its poll). Also fixed:
one key's reveal in an untrusted preview could issue a dynamic credential (#62: the rule is the
resolver's now), signing secrets shown to a grant without `reveal` (#62, #77), a rotator moved
while its retired keys still wait to be revoked through it (#77). Merging #25 into #62 needed
`roll_auth::Grant`'s new `user` field in three places.

An eighteenth independent review (2026-11-15, of #62, #73–#76 and the last fixes against the
other threads' heads) found two high-severity issues, both fixed on their pull requests: an
interrupted admin rotation could lose the only working password (#75: whichever URL logs in is
kept, every change a compare-and-swap, an interrupted rotation finished on the next use), and code
nobody vetted could get a GitHub App token with the App's full power (#62: untrusted callers get no
dynamic credential at all; #73: a registration sets the most a token may reach). Also fixed: a
registration moved to another server with logins still on the old one, Redis' shared default user
rotated (#75), a reader renewing another's lease (#66), a failed product read moving every live
digest (#74), the 2-second sync pass scanning everything under steady writes (#76), restart
failures turning off the operator's cheap path (#69), and an early renewal failing a call while
the token still worked (#62). roll previews resolves untrusted previews without dynamic keys
again (#28), and roll apps keeps one `roll completions` command (alias `completion`). Merging
#74 with #76: `Secrets::source_changed` calls `syncs::due_for_source` in its write.

A seventeenth independent review (2026-11-15, of #62 and #63–#72 against the other threads' heads)
found four high-severity issues, each fixed on its pull request:
- roll apps deploying a fork's preview got its unprotected base's sensitive keys: an untrusted
  ephemeral environment kept the runtime flag (#62: it's read as a non-runtime by everyone, and
  `ForApps` reads one as previews do, leaving out dynamic keys and what doesn't resolve);
- a reveal token could end every lease in its environment (#66: leases record who they were
  issued to; a reader ends only its own);
- a 304 could hide a password its product changed itself (#65: never a 304 for a folder that reads
  a live link, until products report their own rotations);
- the Go and Python clients never logged a workload identity in again, so a watch failed after
  15 minutes (#62: they renew before the token ends and on a 401, reading the OIDC token afresh).

Also fixed: every preview converge writing an audit row (#62), the operator stopping at the first
failed restart and letting a RollSecret's author restart anything in its namespace (#69: opt-in
per workload, every target tried, failures retried), a write and an audit scan on every 304 (#65),
the CSI provider logging in on every mount (#63: a login reused per service account token), and
every node checking the same oldest syncs (#62: each claims its own). For the other threads: roll
MCP's secrets tool descriptions have drifted (seven database engines, rotation of any managed
link, health's newer finding kinds), and roll search should merge before #62, since the landing
branch's in-tree search issues admin keys until it echoes `access`.

A sixteenth independent review (2026-11-15, of #63–#72) found three high-severity bugs, all
fixed on their pull requests: a watch on a caching client delivering old values and stopping
(#65: watches read fresh, answers with problems aren't kept, and a 304 records one
`secrets.revalidate` row a day so health and insights still see the reads), the maker chain stopping
at tokens (#64: resolved through roll-access, and reach judges tokens as their requests are), and
Terraform refusing values roll normalises (#72, with encryption keys now protected from destroy). Also
fixed: restarts on unchanged data (#69), leases a read token couldn't end (#66), a decoy check
passed by throttling (#68), the CSI provider's API over plain HTTP or any host (#63), a signing
secret printed for SIEM sinks (#70) and system indices for search sinks (#71). Merging #70 and #71
together: both add `with_project` to rolld's `syncs.rs` (keep one) and change the stream form's
`urlOk` (keep #71's targets with #70's formats).

A fifteenth independent review (2026-11-14, against Doppler, Infisical, Vault, 1Password, AWS
Secrets Manager and Akeyless, and the other threads' heads) found two high-severity issues, both
fixed: roll apps showed sensitive values to whoever could reveal (`ForApps` never set
`sensitive`), and the operator logged every RollSecret in as itself, so creating one in a
namespace could reach the operator's identity or another team's (now a namespace's own service
account outside the operator's namespaces). Also fixed: client addresses taken from the
client-written `X-Forwarded-For` entry (and MCP's calls audited without one), live rotations
the digest didn't see, resolves that couldn't refuse dynamic credentials (previews), search
keys a build made admin, a sync sweep that could outlast its interval, failed pushes audited as
if nothing went out. The rest of its ranking is above; the other threads have its findings on
their side.

A fourteenth independent review (2026-11-14, of the landing merges) found no lost behaviour in the
store, the providers, the values route or the catalogue; it found where features meet: a workload
identity's `roll run --fallback --watch` started through an outage never logging in again (#35 with
#56: the login is now pending until rolld answers, and a failing or timed-out login counts as no
answer), masking concealing an env file's own plain values (#54 with #49: only values from roll),
a strict read failing on a required key that is sensitive or dynamic (#55 with #46), a reference to
a sensitive key reported as unset (#49 with #46), a reference's read with no answer not falling back
(#35 with #49), and docs and comments merged twice or misplaced: all fixed, tested where a test
guards behaviour.

The landing branch passes roll-secrets' tests (SQLite and Postgres), roll-cli's, rolld's auth and
secrets tests, roll-access's, clippy with `-D warnings`, `pnpm typecheck`, the dashboard's 719
tests, `@roll/secrets`' and the VS Code extension's.

The pull requests that followed #20 (history: by 2026-11-19 each one below is on main, closed, or
replaced; the open ones are in the ranked list and "State" above):

- **#63, a Secrets Store CSI Driver provider** (after #62): `sdk/csi-provider`, a pod's volume
  gets an environment's values as files with no Secret in etcd, each pod logged in with its own
  service account; the driver's gRPC served with Go's standard library.

- **#30, one permission system** (after #20 and #25): a project's tokens are roll-access grants,
  identities' logins get `workload` tokens, `rlst_` is gone.
- **#31, roll apps' deploys get their project's secrets** (after #20 and #26): `ForApps`, linked
  keys marked for apps to rewrite, `may_reveal` by secrets' own rules (`Secrets::caller_of`).
  #30 and #31 both change `caller()`: whichever lands second keeps #30's (no `rlst_`) with
  #31's `caller_of` split.
- **#32, Go and Python clients** (after #20): `sdk/go/secrets`, `sdk/python/roll_secrets`.
- **#33, a Terraform provider** (after #20): environments, keys (a value or a link), identities,
  syncs, tokens and values.
- **#34, a GitHub Action** (after #20): a job's environment through its own OIDC token, masked;
  `scan: true` fails a pull request that adds a stored value.
- **#35, `roll run --fallback`** (after #20): an encrypted copy of the last values, used through an
  outage.
- **#36, a Kubernetes operator** (after #32): RollSecrets pulled with the cluster's own identity,
  and its Helm chart.
- **#37, customer-managed keys** (after #20): a project's data key wrapped by the customer's KMS key,
  set from the project's settings.
- **#38, dynamic AWS credentials** (after #20): a session per lease from a role the project registers.
- **#40, AWS IAM users' access keys** (after #38): two key slots take turns, the old key deleted
  after its grace; a user with two keys already is refused, never pruned.
- **#55, pulling into Kubernetes with External Secrets Operator** (after #20): its webhook
  provider (one store for whole environments and single keys) and `values?dynamic=false`.
- **#61, reach** (after #20): who and what can read a folder or key; `GET …/reach`, `roll secrets
  reach`, a key's "Who can read it…".
- **#60, server credentials under browser-bundle names** (after #20): `NEXT_PUBLIC_`, `VITE_`,
  `PUBLIC_`… holding a server-only value; the write warns, health's `public` finding.
- **#59, `roll completions` and direnv** (after #20): completion scripts for every command; a
  documented `.envrc`.
- **#58, roll secrets for VS Code** (after #20): hovers, warnings and completion where code reads
  a variable; `.env` values replaced by `roll://` references or moved into roll first.
- **#57, workload identities pin their issuer's keys** (after #20): `jwks` on an identity, for a
  cluster's own issuer; `identities add --jwks`, the dashboard's Other OIDC form.
- **#56, a workload identity's login renews itself** (after #20): long-running `roll run
  --watch` in a pod logs in again before its login ends, reading the rotated token file.
- **#54, `roll run` masks values in the command's output** (after #20): stdout and stderr that
  aren't a terminal go through roll, which writes `<concealed by roll>` for each value it added
  (as is, by line, JSON- and URL-encoded); `--mask`, `--no-mask`.
- **#53, change policies per folder** (after #20): a folder of an unprotected environment takes
  changes only through approved requests, with its own approvals and approvers.
- **#52, moving in from Vault trees and AWS Secrets Manager** (after #20): `import --from vault
  --recursive` into folders, `--from aws` through the user's aws CLI.
- **#51, search links on OpenSearch clusters** (after #20): an internal user (`user`,
  `password`) where the cluster has no API keys; the wrong field for a flavor is refused when linked.
- **#50, check-and-set writes** (after #20): `if_version` on a set or delete, refused as `stale`
  when the key moved; the dashboard's editor sends it.
- **#49, `roll://` references in files** (after #20): `roll run --env-file` and `render` resolve
  `roll://ENV/KEY` beside plain values, as 1Password's `op://`.
- **#48, failing rotations in health** (after #20): `rotation_failing` and `revoke_failing`
  findings, with the reason, until roll succeeds; a rotations overview of every managed credential.
- **#47, encryption keys** (after #20): encryption as a service, as Vault's Transit: named,
  versioned keys that never leave roll; encrypt, decrypt (audited), rewrap, data keys, Ed25519
  signatures and HMACs; keys brought from outside, Vault's ciphertexts included.
- **#46, sensitive keys** (after #20): a key tagged `sensitive` reaches only roll's runtimes, syncs
  and workload identities, never a person or a token; the tag is for good.
- **#45, SSH certificates** (after #44): a project's SSH CA signs short-lived user certificates
  for the logins it allows, and `roll ssh` uses them for one session; OpenSSH's formats, checked
  with `ssh-keygen` and a real `sshd` login.
- **#44, a project's own certificate authority** (after #20): short-lived TLS certificates for the
  names its name-constrained CA allows, dynamic or managed, and CSRs it signs; revocation and a
  public CRL; checked with a real TLS handshake and `openssl verify -crl_check`.
- **#43, dynamic GCP and Azure credentials** (after #20): roll as an OIDC issuer
  (`/v1/secrets/oidc`); GCP's workload identity federation and Azure's federated credentials trust
  its token for one project, checked with a decoy project at registration.
- **#42, MongoDB outside roll** (after #41): rotation and a user per lease for replica sets (not
  Atlas, which refuses the user commands on every tier: "MongoDB Atlas" uses its Admin API); the primary only among the seeds, SRV targets inside their domain, SCRAM with the server's
  signature checked.
- **#41, Redis outside roll** (after #39): two ACL users take turns (`#<sha256>` passwords), or a
  user per lease copying a template user's rules; the tenant's replies read by a bounded parser.
- **#39, Postgres, MySQL, SQL Server, ClickHouse and RabbitMQ outside roll** (after #20): two login roles take turns (rotation), or a
  login per lease in a group role (dynamic), over verified TLS to a public address rolld resolved
  itself (Postgres gets a SCRAM verifier, never the password).

Done since the last review: roll search's merge (#22: its links checked live, the conflicts additive); signed-in people manage the secrets of their own projects (People,
under Access), with the canvas guards. main (roll MCP #19 and accounts #18) merged in. roll secrets asks the
caller's roll-access Grant (`GrantGrants`): a grant's request is checked inside the product too,
health and leaks filter themselves, search and findings take any grant, ephemeral environments are
roll-access's `preview` class, and a sync made by a grant pushes only while the grant may.
