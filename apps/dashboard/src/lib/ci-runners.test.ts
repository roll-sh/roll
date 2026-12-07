import { describe, expect, it } from "vitest";
import { runnerSetup, runnerState } from "./ci-runners";

describe("runnerSetup", () => {
  it("starts the runner from the token file, never with the token on a command line", () => {
    const c = runnerSetup("https://api.roll.sh/");
    expect(c.up).toBe("ROLL_API_URL=https://api.roll.sh roll ci runner up --token-file ~/.config/roll/ci-runner.token");
    expect(c.status).toBe("ROLL_API_URL=https://api.roll.sh roll ci runner status --token-file ~/.config/roll/ci-runner.token");
    // The file is written from stdin, readable by its user only.
    expect(c.save).toContain("umask 077");
    for (const line of Object.values(c)) expect(line).not.toMatch(/--token(?!-file)|rlci_/);
  });

  it("says --insecure-http only for plain http to another machine (the CLI refuses it otherwise)", () => {
    expect(runnerSetup("http://10.0.0.5:7070").up).toMatch(/ --insecure-http$/);
    expect(runnerSetup("http://127.0.0.1:7070").up).not.toContain("--insecure-http");
    expect(runnerSetup("http://localhost:7070").up).not.toContain("--insecure-http");
  });
});

describe("runnerState", () => {
  it("tells a runner that never connected from one that went away", () => {
    const machine = { protocol: 1, version: "0.9.0", os: "linux", arch: "x86_64", slots: 2, cpus: 8, memory_mb: 16384 };
    expect(runnerState({ online: true, machine })).toBe("online");
    expect(runnerState({ online: false, machine })).toBe("offline");
    expect(runnerState({ online: false, machine: null })).toBe("never");
    expect(runnerState({ online: true, machine, revoked: true })).toBe("revoked");
    expect(runnerState({ online: false, machine: null, last_seen_at: 1 })).toBe("offline");
  });
});
