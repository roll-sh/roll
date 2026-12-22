import { COMPANY } from "@/lib/company";
import { A, Facts, LegalPage, List, Mail, type Section } from "./page";

const code = (s: string) => <span className="font-mono text-[0.9em] break-all">{s}</span>;

const SECTIONS: Section[] = [
  {
    id: "who",
    title: "1. Who looks after your data",
    body: (
      <>
        <p>
          {COMPANY.name} runs roll and is the controller of the personal data described here: we decide why and how it&apos;s used. We&apos;re registered in {COMPANY.registeredIn} (company number {COMPANY.number}) and with the Information
          Commissioner&apos;s Office (registration {COMPANY.ico}). Our registered office is {COMPANY.office}.
        </p>
        <p>
          For anything about your data, write to <Mail />.
        </p>
        <p>
          Our customers keep data of their own in roll: databases, files, code, logs. If your details are in there, that customer is the controller and we only act on their instructions, under our{" "}
          <A href="/legal/data-processing">data processing terms</A>. Please ask them first.
        </p>
      </>
    ),
  },
  {
    id: "what",
    title: "2. What we collect",
    body: (
      <>
        <h3>What you give us</h3>
        <List
          items={[
            ["Account.", "Your name, handle and email address, your profile, and the organisations and projects you belong to."],
            ["Asking to join.", "Your email address, how you signed in to ask, and your name and login if Google or GitHub told us them."],
            ["Sign-in.", "Your passkeys' public keys, your SSH public keys, and the authenticator app and recovery codes you set up. roll has no passwords."],
            ["Messages.", "What you write to us, and what you write in roll that others can see: comments, reviews, and chats with bots."],
            ["Billing.", "If you buy a plan: your billing name, address and tax number, and what you've paid. Stripe takes the card. We never see its full number."],
          ]}
        />
        <h3>What comes from using roll</h3>
        <List
          items={[
            ["Sessions.", "When you signed in, when you were last active, and which browser and device you used."],
            ["Security records.", "What was done with your account and tokens, when, and from which IP address."],
            ["Usage.", "How much of each product you use, so we can apply your plan's limits and bill you."],
            ["Server logs.", "Technical records of requests and errors."],
          ]}
        />
        <h3>What others give us</h3>
        <List
          items={[
            ["Google, GitHub or your company's sign-in.", "If you sign in that way: your verified email address, your name and your account's id there."],
            ["Services you connect.", "For example, the repositories, issues and commits you sync from GitHub, with their authors' names and email addresses."],
            ["The person who invited you.", "Your email address."],
          ]}
        />
        <p>
          You don&apos;t have to give us any of this, but without an email address we can&apos;t give you an account. We don&apos;t ask for sensitive data, such as about health or beliefs, and we don&apos;t buy data about you.
        </p>
      </>
    ),
  },
  {
    id: "why",
    title: "3. Why we use it, and what lets us",
    body: (
      <>
        <Facts
          head={["What for", "Legal basis"]}
          rows={[
            ["Giving you roll: letting you in, signing you in, running what you ask for, sending the mails that go with it", "Our contract with you, or our legitimate interest in serving the organisation you use roll for"],
            ["Billing and accounts", "Our contract with you, and the law on tax and company records"],
            ["Keeping roll secure: spotting break-ins, abuse and fraud, and keeping audit records", "Our legitimate interest, and yours, in a safe service"],
            ["Fixing faults and planning capacity", "Our legitimate interest in a service that works"],
            ["Answering you", "Our legitimate interest in helping you, or our contract with you"],
            ["Handling reports of illegal content, legal requests and claims", "The law, or our legitimate interest in defending our rights"],
            ["News about roll, if we send any", "Your consent, or our legitimate interest in telling customers about similar services. Every such mail lets you stop them"],
          ]}
        />
        <p>
          We don&apos;t sell your data, show you ads or use your content to train AI models. No decision with a legal or similarly serious effect on you is made by a computer alone.
        </p>
      </>
    ),
  },
  {
    id: "cookies",
    title: "4. Cookies",
    body: (
      <>
        <p>
          roll uses only the cookies it needs to work. There&apos;s no analytics, advertising or tracking, so there&apos;s no cookie banner: the law asks for consent only for cookies that aren&apos;t strictly needed for what you asked for.
        </p>
        <Facts
          head={["Cookie", "What it does", "How long"]}
          rows={[
            [code("__Host-roll_session"), "Keeps you signed in", "Up to 30 days, less if you're away for 7"],
            [code("roll_signed_in"), "Lets a page know to show you as signed in while it loads", "30 days"],
            [code("__Host-roll_email"), "Ties a sign-in mail to the browser that asked for it", "10 minutes"],
            [
              <>
                {code("__Host-roll_oauth")}, {code("__Host-roll_visit_oauth")}, {code("roll_github_oauth")}
              </>,
              "Tie signing in with, or connecting, another service to your browser",
              "10 minutes",
            ],
          ]}
        />
        <p>
          The dashboard also keeps your preferences and unsent drafts in your browser&apos;s own storage, such as the theme or a panel&apos;s width. A preview or app that someone hosts on roll can set its own cookies. If it&apos;s behind a sign-in or a
          share link, roll sets one there to remember that you were let in.
        </p>
        <p>You can delete or block cookies in your browser. Without them you can&apos;t sign in.</p>
      </>
    ),
  },
  {
    id: "sharing",
    title: "5. Who else gets it",
    body: (
      <>
        <List
          items={[
            [
              "Companies that run parts of roll for us.",
              <>
                Hosting, mail, payments. They may use the data only for that. The <A href="/legal/data-processing#subprocessors">list</A> names each one.
              </>,
            ],
            ["Your organisation.", "Its admins see its members, what they did in it, and their security records there."],
            ["Services you connect or sign in with.", "What's needed for the connection to work. This includes the AI provider you choose for your agents. They use it under their own privacy policies."],
            ["Everyone, for what you make public.", "Your handle and profile, public repositories, and the comments and commits in them. A commit carries the name and email address you set in git."],
            ["Authorities and advisers.", "When the law makes us, when someone is in danger, or when we need legal or accounting advice."],
            ["A buyer.", "If roll is sold or merged, the new owner takes on your data under this policy, and we tell you."],
          ]}
        />
      </>
    ),
  },
  {
    id: "transfers",
    title: "6. Where it goes",
    body: (
      <p>
        We&apos;re in the UK, but roll&apos;s servers are in the United States, and most of the companies that help us are there. When your data leaves the UK or the European Economic Area, it&apos;s protected in a way the law accepts: the UK or EU has
        decided that the country or the company&apos;s certification gives enough protection (such as the UK-US data bridge), or the contract has the International Data Transfer Agreement, its Addendum or the EU&apos;s standard contractual clauses. Write to{" "}
        <Mail /> for a copy.
      </p>
    ),
  },
  {
    id: "keeping",
    title: "7. How long we keep it",
    body: (
      <>
        <Facts
          head={["What", "How long"]}
          rows={[
            ["Your request to join the beta", "Until you have an account, or a year after you asked. We delete it sooner if you ask"],
            ["Your account and profile", "Until you delete your account"],
            ["Sessions", "Until you sign out, after 7 days without use, or after 30 days"],
            ["Records of what was done with accounts and tokens", "90 days"],
            ["Server logs", "Up to 30 days"],
            ["Your content", "Until you delete it. Deleted files stay recoverable for the time you set, 7 days unless you change it, and are erased after that"],
            ["Invoices and payment records", "6 years after the end of the financial year, as tax and company law requires"],
            ["Messages to us, reports and complaints", "Up to 6 years, the time in which a legal claim can be made"],
          ]}
        />
        <p>
          When you delete your account, your sign-in methods, sessions, name and email address go at once. We keep your handle and an internal id, so that nobody else can take your name and older records still make sense. Repositories and other work you
          leave behind stay until they&apos;re deleted; write to us if you want yours removed too. Comments and commits in other people&apos;s projects stay with those projects.
        </p>
      </>
    ),
  },
  {
    id: "security",
    title: "8. How we protect it",
    body: (
      <p>
        Connections to roll are encrypted. Secrets and the keys you give us are encrypted again before they&apos;re stored. Session and access tokens are stored only as a hash. You can turn on a second factor, see where you&apos;re signed in, and end any session.
        We mail you when someone signs in from somewhere new. If a breach puts you at high risk, we tell you without undue delay, and we tell the Information Commissioner&apos;s Office when the law requires it.
      </p>
    ),
  },
  {
    id: "rights",
    title: "9. Your rights",
    body: (
      <>
        <p>Under UK data protection law, and the EU&apos;s if it covers you, you can ask us to:</p>
        <List
          items={[
            ["show you", "the data we hold about you, and give you a copy;"],
            ["correct", "it if it's wrong;"],
            ["delete", "it;"],
            ["limit", "what we do with it;"],
            ["move", "it to you or another service, in a format a computer can read;"],
            ["stop", "using it where we rely on legitimate interest, and always for marketing. You have this right to object at any time."],
          ]}
        />
        <p>
          Where we rely on your consent, you can take it back whenever you like. Much of this you can do yourself: your account page has your details, <em className="not-italic text-fg">Export your data</em> and the button to delete your account. For the rest, write to{" "}
          <Mail />. It&apos;s free, and we answer within a month. If a request is complex, the law lets us take up to two months more, and we&apos;ll tell you if so. We may need to check that it&apos;s you.
        </p>
      </>
    ),
  },
  {
    id: "complaints",
    title: "10. Complaints about your data",
    body: (
      <>
        <p>
          If you think we&apos;ve got something wrong with your data, complain to <Mail />, with &ldquo;Data complaint&rdquo; in the subject, or by post. We confirm that we have it within 30 days, look into it without undue delay, keep you informed, and
          tell you the outcome.
        </p>
        <p>
          You can also complain to the Information Commissioner&apos;s Office, the UK&apos;s regulator, at <A href="https://ico.org.uk/make-a-complaint/">ico.org.uk/make-a-complaint</A> or on 0303 123 1113. If you live in the EEA, you can go to your own
          country&apos;s regulator. You can also go to court.
        </p>
      </>
    ),
  },
  {
    id: "children",
    title: "11. Children",
    body: (
      <p>
        roll is for adults, and you must be 18 to have an account. If you think a child has given us their data, tell us at <Mail /> and we&apos;ll delete it.
      </p>
    ),
  },
  {
    id: "changes",
    title: "12. Changes to this policy",
    body: <p>When we change this policy, we change the date at the top. If a change matters to you, we tell you by email or in the dashboard before it takes effect.</p>,
  },
];

export function Privacy() {
  return <LegalPage slug="privacy" title="Privacy policy" lede="What roll keeps about you, why, for how long, and what you can ask of us." updated="22 December 2026" sections={SECTIONS} />;
}
