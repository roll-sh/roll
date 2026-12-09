import { mkdir, mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { fromBucket, keep, serveAssets, sign } from "../../assets.mjs";

let dir = "";
afterEach(() => rm(dir, { recursive: true, force: true }));

async function build(name: string, files: string[]) {
  const own = join(dir, name);
  await mkdir(own, { recursive: true });
  for (const f of files) await writeFile(join(own, f), `// ${f}\n`);
  return own;
}

describe("the dashboard's assets across deploys", () => {
  it("still serves an old build's chunks after the next build, drops them after the last kept one, and never lets a miss be cached", async () => {
    dir = await mkdtemp(join(tmpdir(), "roll-assets-"));
    const history = join(dir, "history");
    await keep(await build("a", ["index-A1.js", "code-A2.js", "shared-S.js"]), history, "a", 2);
    await keep(await build("b", ["index-B1.js", "shared-S.js"]), history, "b", 2);

    // A tab that loaded build a, on a node of build b, opens a page whose chunk it hasn't loaded.
    const serve = serveAssets(history);
    const old = await serve(new Request("https://roll.sh/assets/code-A2.js"));
    expect(old.status).toBe(200);
    expect(old.headers.get("cache-control")).toContain("immutable");
    // Read to the end: the file stays open until its body is (Node 26 fails a handle left to GC).
    expect(await old.text()).toBe("// code-A2.js\n");

    const miss = await serve(new Request("https://roll.sh/assets/code-Z9.js"));
    expect(miss.status).toBe(404);
    expect(miss.headers.get("cache-control")).toBe("no-store");

    // Two builds kept: the third drops build a's own files, not what b still uses.
    await keep(await build("c", ["index-C1.js", "shared-S.js"]), history, "c", 2);
    expect((await readdir(join(history, "assets"))).sort()).toEqual(["index-B1.js", "index-C1.js", "shared-S.js"]);
    expect((await serve(new Request("https://roll.sh/assets/code-A2.js"))).status).toBe(404);
  });
});

describe("a newer build's assets on a node of an older one", () => {
  it("fetches a local miss from the bucket with the task's credentials, caches it for good only when found, and never asks for what isn't an asset", async () => {
    dir = await mkdtemp(join(tmpdir(), "roll-assets-"));
    const history = join(dir, "history");
    await keep(await build("old", ["index-O1.js"]), history, "old");
    const asked: { url: string; headers: Record<string, string> }[] = [];
    let bucketUp = true;
    const fetch = async (url: string, init: { headers?: Record<string, string> }) => {
      asked.push({ url, headers: init.headers ?? {} });
      if (url === "http://169.254.170.2/v2/credentials/task") {
        return Response.json({ AccessKeyId: "AKIDTASK", SecretAccessKey: "secret", Token: "session", Expiration: "2026-12-09T15:00:00Z" });
      }
      if (!bucketUp) return new Response("<Error/>", { status: 500 });
      if (url.endsWith("/dashboard/assets/index-N1.js")) return new Response("// new\n", { headers: { "content-length": "7" } });
      return new Response("<Error><Code>NoSuchKey</Code></Error>", { status: 404 });
    };
    const env = { ROLL_DASHBOARD_ASSETS_BUCKET: "roll-cloud-data-1", AWS_REGION: "us-east-1", AWS_CONTAINER_CREDENTIALS_RELATIVE_URI: "/v2/credentials/task" };
    const serve = serveAssets(history, fromBucket(env, { fetch, now: () => Date.parse("2026-12-09T14:36:00Z") }));

    // The old build's own: from disk, the bucket never asked.
    expect(await (await serve(new Request("https://roll.sh/assets/index-O1.js"))).text()).toBe("// index-O1.js\n");
    expect(asked).toHaveLength(0);

    const found = await serve(new Request("https://roll.sh/assets/index-N1.js"));
    expect(found.status).toBe(200);
    expect(found.headers.get("cache-control")).toBe("max-age=31536000, immutable");
    expect(found.headers.get("content-type")).toBe("text/javascript");
    expect(await found.text()).toBe("// new\n");
    const get = asked.find((a) => a.url.startsWith("https://"))!;
    expect(get.url).toBe("https://roll-cloud-data-1.s3.us-east-1.amazonaws.com/dashboard/assets/index-N1.js");
    expect(get.headers["x-amz-security-token"]).toBe("session");
    expect(get.headers.authorization).toMatch(/^AWS4-HMAC-SHA256 Credential=AKIDTASK\/20261209\/us-east-1\/s3\/aws4_request, /);

    const miss = await serve(new Request("https://roll.sh/assets/index-Z9.js"));
    expect(miss.status).toBe(404);
    expect(miss.headers.get("cache-control")).toBe("no-store");

    bucketUp = false;
    const down = await serve(new Request("https://roll.sh/assets/index-N2.js"));
    expect(down.status).toBe(502);
    expect(down.headers.get("cache-control")).toBe("no-store");

    // Not a name Vite writes: a 404 without asking the bucket.
    const before = asked.length;
    expect((await serve(new Request("https://roll.sh/assets/..%2Fbuilds%2FORDER"))).status).toBe(404);
    expect((await serve(new Request("https://roll.sh/assets/a/b.js"))).status).toBe(404);
    expect(asked).toHaveLength(before);
    // The task's credentials were fetched once and kept.
    expect(asked.filter((a) => a.url.startsWith("http://169.254.170.2"))).toHaveLength(1);
  });

  it("signs as AWS's Signature Version 4 example for GET Object does", () => {
    const headers = sign({
      method: "GET",
      host: "examplebucket.s3.amazonaws.com",
      path: "/test.txt",
      region: "us-east-1",
      service: "s3",
      credentials: { accessKeyId: "AKIAIOSFODNN7EXAMPLE", secretAccessKey: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY" },
      date: new Date("2013-05-24T00:00:00Z"),
      payload: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
      extra: { Range: "bytes=0-9" },
    });
    expect(headers.authorization).toBe(
      "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41",
    );
  });
});
