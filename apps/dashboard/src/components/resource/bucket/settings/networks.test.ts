import { expect, it } from "vitest";
import { networks, openTo } from "./networks";

const rule = (more: object) => ({ Statement: [{ Effect: "Allow", Principal: "*", Action: "s3:GetObject", Resource: "arn:aws:s3:::site/*", ...more }] });
const from = (range: string | string[]) => ({ Condition: { IpAddress: { "aws:SourceIp": range } } });

it("names from where a private folder is still open through the policy", () => {
  const of = (more: object) => networks(rule(more), "site", "drafts/");
  expect(of(from("10.0.0.0/8"))).toEqual(["10.0.0.0/8"]);
  expect(of({ ...from(["10.0.0.0/8", "192.168.1.7"]), Principal: { AWS: ["*"] }, Action: ["s3:Get*"], Resource: "arn:aws:s3:::site/drafts/2026/*" })).toEqual(["10.0.0.0/8", "192.168.1.7"]);
  expect(of({ Condition: { StringEquals: { "aws:SourceVpce": "vpce-1" } } })).toEqual(["some"]);
  // Public, so a private folder stops it; about something else; for somebody who's named; a refusal.
  for (const none of [{}, from("0.0.0.0/0"), from(["10.0.0.0/8", "0.0.0.0/1"]), { ...from("10.0.0.0/8"), Resource: "arn:aws:s3:::site/public/*" }, { ...from("10.0.0.0/8"), Action: "s3:PutObject" }, { ...from("10.0.0.0/8"), Principal: { AWS: "123" } }, { ...from("10.0.0.0/8"), Effect: "Deny" }]) expect(of(none)).toEqual([]);
  expect(networks(null, "site", "drafts/")).toEqual([]);
  expect([openTo([]), openTo(["10.0.0.0/8"]), openTo(["some"]), openTo(["a", "b", "c"])]).toEqual([undefined, "Open to 10.0.0.0/8 through the bucket's policy", "Open to some networks or accounts through the bucket's policy", "Open to a and 2 more networks through the bucket's policy"]);
});
