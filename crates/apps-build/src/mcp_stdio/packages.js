// roll's, written into a stdio MCP server's image by apps_build::mcp_stdio (docs/mcp.md, "stdio
// servers"): after npm installed the server, it reads `npm audit signatures --json
// --include-attestations` and stops the build on an invalid signature or attestation (a missing
// signature is only counted). Then it writes what was installed, for roll's bridge to answer:
// the lockfile, whole, and which packages have verified provenance.
'use strict'
const fs = require('fs')
const path = require('path')
const [audit, out] = process.argv.slice(2)

function fail (why) {
  console.error(`roll: ${why}`)
  process.exit(1)
}

let sig = null
try {
  sig = JSON.parse(fs.readFileSync(audit, 'utf8'))
} catch {}
if (!sig || !Array.isArray(sig.invalid) || !Array.isArray(sig.missing)) {
  fail('npm audit signatures could not check the installed packages (its error is above), so nothing is deployed')
}
if (sig.invalid.length > 0) {
  for (const p of sig.invalid) {
    console.error(`roll: ${p.name}@${p.version}: ${p.code === 'EATTESTATIONVERIFY' ? 'its attestation' : 'its registry signature'} is invalid`)
  }
  fail(`${sig.invalid.length} installed package(s) failed npm's signature check, so nothing is deployed`)
}
// Provenance is shown, never required. Without `verified` (an npm that doesn't know
// --include-attestations), it's unknown.
const provenance = {}
if (Array.isArray(sig.verified)) {
  for (const v of sig.verified) {
    provenance[`${v.name}@${v.version}`] = Boolean(v.attestations && v.attestations.provenance)
  }
}
const lock = fs.readFileSync('package-lock.json', 'utf8')
fs.mkdirSync(path.dirname(out), { recursive: true })
fs.writeFileSync(out, JSON.stringify({
  manager: 'npm',
  lock,
  provenance: Array.isArray(sig.verified) ? provenance : null,
  missing_signatures: sig.missing.map(m => `${m.name}@${m.version}`),
}))
console.log(`roll: ${sig.missing.length} installed package(s) without a registry signature, none invalid`)
