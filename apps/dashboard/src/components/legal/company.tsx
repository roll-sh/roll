import { COMPANY, LEGAL, legalHref } from "@/lib/company";
import { A, Facts, LegalPage, List, Mail, type Section } from "./page";

const SECTIONS: Section[] = [
  {
    id: "company",
    title: "The company",
    body: (
      <Facts
        head={["", ""]}
        rows={[
          ["Name", COMPANY.name],
          ["Kind", "Private limited company"],
          ["Registered in", COMPANY.registeredIn],
          ["Company number", <A href={`https://find-and-update.company-information.service.gov.uk/company/${COMPANY.number}`}>{COMPANY.number}</A>],
          ["Registered office", COMPANY.office],
          ["Data protection", `Registered with the Information Commissioner's Office, ${COMPANY.ico}`],
          ...(COMPANY.vat ? [["VAT number", COMPANY.vat]] : []),
          ["Email", <Mail />],
        ]}
      />
    ),
  },
  {
    id: "documents",
    title: "The documents",
    body: (
      <List
        items={LEGAL.map((l) => (
          <>
            <A href={legalHref(l.slug)}>{l.title}</A>. {l.body}
          </>
        ))}
      />
    ),
  },
  {
    id: "report",
    title: "Report something",
    body: (
      <>
        <p>
          To report illegal or harmful content, abuse, or something that infringes your rights, write to <Mail /> with &ldquo;Report&rdquo; in the subject. Anyone can, with or without an account. Tell us:
        </p>
        <List
          items={[
            "the link to it;",
            "what's wrong with it, and which law it breaks if you know;",
            "for copyright or another right of yours, what the right is, that you own it or act for the owner, and that what you say is true;",
            "how to reach you. You can stay anonymous, but then we can't tell you what we did.",
          ]}
        />
        <p>We look at every report, act quickly on what&apos;s illegal, and tell you what we decided. If someone is in immediate danger, call 999 or your local emergency number first.</p>
      </>
    ),
  },
  {
    id: "complaints",
    title: "Complain",
    body: (
      <>
        <p>
          If you&apos;re unhappy with roll, with a decision about your content or account, or with how we handled a report, write to <Mail /> with &ldquo;Complaint&rdquo; in the subject, or by post to our registered office. Say what happened and what
          you&apos;d like us to do.
        </p>
        <List
          items={[
            "We confirm that we have it, look into it promptly, and tell you the outcome and why.",
            "If we took down content or limited an account wrongly, we put it back.",
            "If you think we didn't do what the Online Safety Act asks of us, you can complain to us in the same way.",
            <>
              For complaints about your personal data, see <A href="/legal/privacy#complaints">the privacy policy</A>: you can also go to the Information Commissioner&apos;s Office.
            </>,
          ]}
        />
        <p>None of this takes away your right to go to court.</p>
      </>
    ),
  },
  {
    id: "security",
    title: "Security",
    body: (
      <p>
        If you&apos;ve found a security hole in roll, write to <Mail /> with &ldquo;Security&rdquo; in the subject. Please give us time to fix it before you tell anyone else.
      </p>
    ),
  },
];

export function Company() {
  return <LegalPage title="The company behind roll" lede={`roll is a service of ${COMPANY.name}. Here's who we are, how to reach us, and what we've agreed with you.`} sections={SECTIONS} />;
}
