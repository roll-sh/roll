import { COMPANY } from "@/lib/company";
import { A, Facts, LegalPage, List, Mail, type Section } from "./page";

const SECTIONS: Section[] = [
  {
    id: "scope",
    title: "1. When these terms apply",
    body: (
      <>
        <p>
          You may keep personal data about other people in roll: your users, customers or staff. For that data you&apos;re the controller (or act for one), and {COMPANY.name} is your processor. These terms are the contract that Article 28 of the UK GDPR,
          and of the EU GDPR where it applies, asks for. They&apos;re part of our <A href="/legal/terms">terms of service</A>, so you don&apos;t need to sign anything. If you need a signed copy, write to <Mail />.
        </p>
        <p>Words such as controller, processor and personal data mean what they mean in data protection law. For data about your own account, we&apos;re the controller, and the <A href="/legal/privacy">privacy policy</A> applies.</p>
      </>
    ),
  },
  {
    id: "processing",
    title: "2. What we process",
    body: (
      <Facts
        head={["", ""]}
        rows={[
          ["What for", "Running the roll products you use"],
          ["What we do with it", "Store, copy, send, show, back up and delete it, and run your code on it, as you tell us to through roll"],
          ["How long", "While you use roll, and until it's deleted under section 9"],
          ["Whose data", "Whoever you decide: for example your users, customers, staff and contributors"],
          ["What kind", "Whatever you decide to put in roll. Tell us before you keep special category data, such as about health, or data about criminal offences"],
        ]}
      />
    ),
  },
  {
    id: "instructions",
    title: "3. Your instructions",
    body: (
      <>
        <p>
          We process the data only on your documented instructions, including on sending it abroad. Your instructions are these terms and what you do in roll. If the law makes us do something else with it, we tell you first unless the law forbids that. If we
          think an instruction breaks data protection law, we tell you straight away.
        </p>
        <p>You make sure that you&apos;re allowed to put the data in roll and that your instructions are lawful.</p>
      </>
    ),
  },
  {
    id: "people",
    title: "4. Our people",
    body: <p>Only people who need the data to run or support roll can reach it, and they&apos;re bound to keep it confidential.</p>,
  },
  {
    id: "security",
    title: "5. Security",
    body: (
      <>
        <p>We protect the data with technical and organisational measures that fit the risk, including:</p>
        <List
          items={[
            "encrypted connections to roll;",
            "secrets and keys encrypted before they're stored, and access tokens stored only as a hash;",
            "customers' projects kept apart, with every request checked against who may do what;",
            "a second factor, passkeys and company sign-in for your people;",
            "a log of what was done with accounts and tokens;",
            "durable storage, and ways to go back to an earlier state.",
          ]}
        />
        <p>We may change these measures as long as the protection doesn&apos;t get weaker. You choose the settings, such as who has access and how long data is kept.</p>
      </>
    ),
  },
  {
    id: "subprocessors",
    title: "6. Who else handles it",
    body: (
      <>
        <p>You allow us to use other companies (subprocessors) to run roll. These are the ones we use now, for this data and for the data in the privacy policy:</p>
        <Facts
          head={["Company", "What for", "Where"]}
          rows={[
            ["Amazon Web Services", "Hosting, storage and sending mail", "United States"],
            ["PlanetScale", "The database behind accounts and settings", "United States"],
            ["OVHcloud", "The servers that sandboxes run on", "United States"],
            ["Cloudflare", "Network, protection from attacks, and storage of sandboxes' disks", "Worldwide"],
            ["Google", "Our own email, when you write to us", "Worldwide"],
            ["Stripe", "Payments, if you buy a plan", "United States and Ireland"],
          ]}
        />
        <p>
          Each is bound by a contract with the same data protection duties as these terms, and we answer to you for what they do. We tell you by email or in the dashboard at least 30 days before we add or replace one. If you have a good data protection
          reason against it, tell us in that time. If we can&apos;t find a way round it, you can end your plan and we refund what you&apos;ve paid for time after it ends.
        </p>
        <p>Services you connect yourself, such as GitHub, Slack or an AI provider, aren&apos;t our subprocessors. You send them the data under your own agreement with them.</p>
      </>
    ),
  },
  {
    id: "abroad",
    title: "7. Sending it abroad",
    body: (
      <p>
        roll runs in the United States, and by using it you tell us to process the data there. When we send it out of the UK or the European Economic Area, we do it only in a way data protection law allows: to a country or company that the UK or EU has decided
        gives enough protection, or under the International Data Transfer Agreement, its Addendum or the EU&apos;s standard contractual clauses.
      </p>
    ),
  },
  {
    id: "help",
    title: "8. Helping you",
    body: (
      <List
        items={[
          ["Requests.", "If someone asks us about data you keep in roll, we send them to you, and help you answer as far as we can."],
          ["Breaches.", "If there's a breach of your data, we tell you without undue delay after we find out: what happened, what data it touched, and what we're doing. We keep you up to date as we learn more."],
          ["Your own duties.", "We help you with security, impact assessments and talking to regulators, with what we know about how roll handles the data."],
          ["Audits.", "We give you what you need to show that these terms are kept. If that isn't enough, you or an auditor you choose, bound to confidentiality, can inspect how we handle your data. Give us 30 days' notice, unless a regulator needs it sooner, and don't do it more than once a year without a reason such as a breach."],
        ]}
      />
    ),
  },
  {
    id: "end",
    title: "9. When you stop",
    body: (
      <p>
        You can export and delete your data at any time while you use roll. When your use ends, tell us whether to return it or delete it. If you don&apos;t tell us, we delete it after 30 days. We then delete the copies that are left, unless the law makes us
        keep them.
      </p>
    ),
  },
  {
    id: "rest",
    title: "10. The rest",
    body: <p>If these terms and the terms of service disagree about personal data, these win. The limits on liability, the law and the courts are the ones in the terms of service. Nothing here limits anyone&apos;s rights under data protection law.</p>,
  },
];

export function DataProcessing() {
  return (
    <LegalPage
      slug="data-processing"
      title="Data processing terms"
      lede="For the personal data you keep in roll about other people: what we do with it, how it's protected, and who else handles it."
      updated="22 December 2026"
      sections={SECTIONS}
    />
  );
}
