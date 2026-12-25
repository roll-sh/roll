import { expect, it } from "vitest";
import { namedLikeSecret, pickedFolder, sorted } from "./folder-rules";

const folder = (files: Record<string, string>) => pickedFolder(Object.entries(files).map(([path, text]) => Object.defineProperty(new File([text], path.split("/").at(-1)!), "webkitRelativePath", { value: "app/" + path }))).nodes;

// crates/roll-cli's `roll_up_leaves_out_ignored_files_and_local_env_files`: the same folder gives the same deploy both ways.
it("leaves out what roll up does: ignored files, in any folder of it, and every .env with values", async () => {
  const { files, left } = await sorted(
    folder({
      ".gitignore": "dist/\n*.log\n!keep.log\n",
      ".dockerignore": "notes.md\n",
      ".rollignore": "fixtures/\n!big.log\n",
      "docs/.gitignore": "/draft.md\n",
      ...Object.fromEntries(["server.js", ".env.example", ".npmrc", "src/index.js", "keep.log", "big.log", "docs/a/draft.md"].map((f) => [f, "ok"])),
      ...Object.fromEntries([".env", ".env.local", "src/.env.production", "dist/bundle.js", "debug.log", "src/debug.log", "notes.md", "fixtures/big.json", "docs/draft.md", "node_modules/x/index.js", ".git/HEAD"].map((f) => [f, "secret or ignored"])),
    }),
  );
  expect(files.map((f) => f.path).sort()).toEqual([".dockerignore", ".env.example", ".gitignore", ".npmrc", ".rollignore", "big.log", "docs/.gitignore", "docs/a/draft.md", "keep.log", "server.js", "src/index.js"]);
  // A whole folder once, and which file says so.
  expect(left.find((l) => l.path === "dist")).toEqual({ path: "dist", folder: true, why: ".gitignore" });
  expect(left.find((l) => l.path === "fixtures")?.why).toBe(".rollignore");
});

it("knows a key, a login and a database by the name", () => {
  expect(["certs/server.key", "a.pem", ".npmrc", "id_ed25519", "service-account.json", "shop-firebase-adminsdk-x1.json", "dump.sql", "prod_backup_2026.sql", "dev.db"].filter((f) => !namedLikeSecret(f))).toEqual([]);
  expect(["id_rsa.pub", "migrations/0001_init.sql", "package.json", "src/key.ts", "backup.ts", "credentials.ts"].filter(namedLikeSecret)).toEqual([]);
});
