import { describe, expect, it } from "vitest";
import { ownerTabs } from "./owner-page";
import { artifactLabel, imageRef, packageHref, packagesQuery, pullCommand, readPackagesFilter, realPlatforms, validPackageName } from "./packages-api";

describe("package names and links", () => {
  it("takes OCI names of one to four components, and none a /v2 path would read two ways", () => {
    for (const ok of ["api", "shop/web", "a/b/c/d", "my-app", "my_app", "my.app", "a--b"]) expect(validPackageName(ok), ok).toBe(true);
    for (const bad of ["", "API", "a/b/c/d/e", "-api", "api-", "a//b", "shop/blobs", "tags", "a b", "x".repeat(201)]) expect(validPackageName(bad), bad).toBe(false);
  });

  it("links a package by its name, slashes kept, and names an image by tag or digest", () => {
    expect(packageHref("acme", "shop/web")).toBe("/packages/acme/shop/web");
    expect(imageRef("roll.sh", "acme/api")).toBe("roll.sh/acme/api");
    expect(imageRef("roll.sh", "acme/api", "1.4.0")).toBe("roll.sh/acme/api:1.4.0");
    expect(imageRef("roll.sh", "acme/api", "sha256:ab")).toBe("roll.sh/acme/api@sha256:ab");
  });

  it("pulls with the tool the kind is made for", () => {
    const latest = { tag: "1.4.0", digest: "sha256:ab", pushed_at: 0 };
    expect(pullCommand({ image: "roll.sh/acme/api", kind: "container", latest })).toBe("docker pull roll.sh/acme/api:1.4.0");
    expect(pullCommand({ image: "roll.sh/acme/charts", kind: "helm", latest })).toBe("helm pull oci://roll.sh/acme/charts --version 1.4.0");
    expect(pullCommand({ image: "roll.sh/acme/filter", kind: "wasm", latest })).toBe("oras pull roll.sh/acme/filter:1.4.0");
    expect(pullCommand({ image: "roll.sh/acme/api", kind: "container", latest: null })).toBe("docker pull roll.sh/acme/api");
  });

  it("says what a referrer is, and leaves an index's attestation manifests out of its platforms", () => {
    expect(artifactLabel("application/vnd.dev.cosign.artifact.sig.v1+json")).toBe("Signature");
    expect(artifactLabel("application/spdx+json")).toBe("SBOM");
    expect(artifactLabel("application/vnd.in-toto+json")).toBe("Attestation");
    expect(artifactLabel(null)).toBe("Artifact");
    expect(realPlatforms([{ os: "linux", architecture: "arm64" }, { os: "unknown", architecture: "unknown" }])).toEqual([{ os: "linux", architecture: "arm64" }]);
  });
});

describe("the Packages tab", () => {
  it("is there for everyone where the registry runs, after Repositories", () => {
    const reader = { member: false, manager: false };
    expect(ownerTabs({ kind: "org" }, reader, true)).toEqual(["overview", "repositories", "packages"]);
    expect(ownerTabs({ kind: "user" }, reader, true)).toEqual(["overview", "repositories", "packages", "stars"]);
    expect(ownerTabs({ kind: "org" }, reader)).not.toContain("packages");
  });

  it("keeps its filter in the URL, leaving out the defaults", () => {
    expect(packagesQuery(readPackagesFilter({}))).toBe("?tab=packages");
    const f = readPackagesFilter({ q: " api ", kind: "helm", sort: "pulls", view: "trash" });
    expect(f).toEqual({ q: "api", kind: "helm", sort: "pulls", trash: true });
    expect(packagesQuery(f)).toBe("?tab=packages&view=trash&q=api&kind=helm&sort=pulls");
    expect(readPackagesFilter({ kind: "npm", sort: "stars" })).toEqual({ q: "", kind: "", sort: "updated", trash: false });
  });
});
