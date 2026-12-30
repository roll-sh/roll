// mysql2's pool against a database on the fleet (../mysql.rs, `Driver`). A row is one transaction over two tables, sent again until it is
// confirmed. Says `ack <n> <ms waited>`, `error <kind>` and `problem <what>`.
import { readFileSync } from "node:fs"
import mysql from "mysql2/promise"

const { HOST, USER_NAME, PASSWORD, PATIENCE_MS } = process.env
const patience = Number(PATIENCE_MS)
const pool = mysql.createPool({ host: HOST, port: 3306, user: USER_NAME, password: PASSWORD, database: "app", ssl: { ca: readFileSync("/ca.crt") }, connectionLimit: 5, connectTimeout: patience, enableKeepAlive: true })
const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
let stops = false
process.on("SIGTERM", () => (stops = true))

const kind = (e) => (e.code === "PROTOCOL_SEQUENCE_TIMEOUT" ? "timeout" : `${e.errno ?? ""} ${e.code ?? e.message}`.trim())

/** "done", "there" (its key was there already), or an error: `unclear` if it came at the COMMIT. */
async function write(n) {
  let c
  try {
    c = await pool.getConnection()
  } catch (e) {
    return { error: `connect ${kind(e)}` }
  }
  let commits = false
  try {
    await c.query({ sql: "BEGIN", timeout: patience })
    for (const t of ["a", "b"]) await c.query({ sql: `INSERT INTO ${t} VALUES (?, ?)`, values: [n, `row ${n}`], timeout: patience })
    commits = true
    await c.query({ sql: "COMMIT", timeout: patience })
    c.release()
    return { done: true }
  } catch (e) {
    c.destroy()
    return e.errno === 1062 ? { there: true } : { error: kind(e), unclear: commits }
  }
}

for (let n = 1; !stops; n++) {
  const began = Date.now()
  let unclear = false
  for (;;) {
    const r = await write(n)
    if (r.there && !unclear) console.log(`problem row ${n} is there, though every error so far came before its COMMIT`)
    if (r.done || r.there) break
    unclear ||= r.unclear
    console.log(`error ${r.error}`)
    if (Date.now() - began > 90_000) {
      console.log(`problem row ${n}: not confirmed for 90 s`)
      break
    }
    await sleep(250)
  }
  if (Date.now() - began <= 90_000) console.log(`ack ${n} ${Date.now() - began}`)
  await sleep(25)
}
process.exit(0)
