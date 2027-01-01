import { COMPANY } from "@/lib/company";
import { A, LegalPage, List, Mail, type Section } from "./page";

const SECTIONS: Section[] = [
  {
    id: "agreement",
    title: "1. This agreement",
    body: (
      <>
        <p>
          These terms are a contract between you and {COMPANY.name} (&ldquo;we&rdquo;, &ldquo;us&rdquo;) for using roll: the website, the dashboard, the APIs, the <span className="font-mono text-[0.9em]">roll</span> command line, the desktop app and
          every product behind them. You accept them by making an account or using roll. If you don&apos;t agree with them, don&apos;t use roll.
        </p>
        <p>If you use roll for a company or another organisation, you accept these terms for it and confirm that you&apos;re allowed to. &ldquo;You&rdquo; then means that organisation too.</p>
        <p>
          Our <A href="/legal/data-processing">data processing terms</A> are part of this contract. Our <A href="/legal/privacy">privacy policy</A> explains what we do with your personal data. If you and we have signed a separate agreement, it wins
          where it says something different.
        </p>
      </>
    ),
  },
  {
    id: "who-we-are",
    title: "2. Who we are",
    body: (
      <>
        <p>
          roll is a service of {COMPANY.name}, a private limited company registered in {COMPANY.registeredIn} with company number {COMPANY.number}. Our registered office is {COMPANY.office}.
        </p>
        <p>
          Write to us at <Mail /> or by post at that address. More ways to reach us, and how to complain, are on the <A href="/legal">company page</A>.
        </p>
      </>
    ),
  },
  {
    id: "account",
    title: "3. Your account",
    body: (
      <>
        <p>You must be at least 18 to have an account. roll is in beta: anyone can ask for an account, and we decide who gets one and when.</p>
        <List
          items={[
            "Give us accurate details and keep your email address up to date. It's where we send notices.",
            "Keep your sign-in methods, tokens and keys secret. An account is for one person; give each teammate their own.",
            <>
              What&apos;s done with your account, your tokens or your bots and agents counts as done by you, unless it happened because we failed to protect them. Tell us at <Mail /> as soon as you think someone else has got in.
            </>,
            "An organisation's owners and admins control what's in it, who's in it and what its members can reach.",
          ]}
        />
      </>
    ),
  },
  {
    id: "acceptable-use",
    title: "4. What you can't do",
    body: (
      <>
        <p>Use roll within the law, and don&apos;t use it, or let anyone else use what you run on it, to:</p>
        <List
          items={[
            "store, publish or share anything illegal, including terrorist content, child sexual abuse material, fraud, threats, harassment, incitement to hatred or violence, or intimate images shared without consent;",
            "infringe anyone's copyright, trade marks, privacy or other rights;",
            "send spam, phish, or pretend to be someone you're not;",
            "make or spread malware, attack or scan systems without their owner's permission, or run denial-of-service attacks;",
            "mine cryptocurrency, or resell bare compute, without our written agreement;",
            "get around limits, quotas, billing or security, or reach another customer's data;",
            "put so much load on roll that others can't use it;",
            "break sanctions or export-control law that applies to you or us.",
          ]}
        />
        <p>
          Security research on your own account is welcome. If you find a hole in roll, tell us at <Mail /> before you tell anyone else, and don&apos;t touch other people&apos;s data.
        </p>
      </>
    ),
  },
  {
    id: "content",
    title: "5. Your content",
    body: (
      <>
        <p>
          Your content is what you or your people put in roll or make with it: code, data, files, messages, secrets, settings. It stays yours. You give us permission to host, copy, process and show it only as far as we need to run roll for you, keep it
          secure and follow the law. That permission ends when the content is deleted, apart from copies others made of what you published.
        </p>
        <p>
          What you make public, such as a public repository or your profile, anyone can see, and people signed in can comment on it or copy it. What others may do with public code is up to the licence you give it.
        </p>
        <p>You confirm that you have the rights to what you put in roll. We don&apos;t use your content to train AI models.</p>
        <p>Keep your own copy of anything you can&apos;t afford to lose. roll keeps your data on durable storage and has ways to go back, but it isn&apos;t your only backup.</p>
      </>
    ),
  },
  {
    id: "harmful-content",
    title: "6. Illegal content, reports and takedowns",
    body: (
      <>
        <p>roll lets people publish content that others can see. This is how we protect them from illegal content:</p>
        <List
          items={[
            ["Terrorism.", "It's banned. We remove it as soon as we know about it, close the account behind it, and tell the police where the law requires it or someone may be in danger."],
            ["Child sexual abuse and exploitation.", "It's banned. We remove it as soon as we know about it, close the account, and report it to the authorities."],
            [
              "Other illegal content.",
              "The same goes for the other offences the Online Safety Act 2023 names, such as fraud, threats, stalking, hate crimes, intimate image abuse, and selling drugs or weapons. We look at each report, and quickly take down what we judge to be illegal.",
            ],
          ]}
        />
        <p>We don&apos;t scan for illegal content with automated tools. We act on reports and on what we find while running roll.</p>
        <p>
          Anyone can report content, with or without an account: <A href="/legal#report">how to report something</A>. If we remove your content or limit your account, we tell you why, unless the law stops us, and you can{" "}
          <A href="/legal#complaints">ask us to look again</A>.
        </p>
        <p>
          <strong className="font-medium text-fg">Your right to go to court.</strong> If we take down or restrict your content, or suspend or ban you, in breach of these terms, you have the right to bring a claim against us for breach of contract.
        </p>
      </>
    ),
  },
  {
    id: "agents",
    title: "7. Agents, bots and AI",
    body: (
      <>
        <p>
          roll runs coding agents and bots for you. They work on AI models from providers you choose, with your own subscription or key. Your agreement with that provider covers that use, and it&apos;s up to you to keep to it. What an agent needs for a
          task, such as your prompt and the code it&apos;s working on, goes to that provider.
        </p>
        <p>
          AI makes mistakes. Check what an agent wrote or did before you rely on it. You decide what your agents may reach and what needs your approval, and you&apos;re responsible for what they do with that access.
        </p>
      </>
    ),
  },
  {
    id: "paying",
    title: "8. Plans and paying",
    body: (
      <>
        <p>
          Paid plans are for people acting in their trade, business or profession, not for consumers. By buying one you confirm that&apos;s you, and you give us your business&apos;s legal name and, if it has one, its VAT number.
        </p>
        <List
          items={[
            ["Price.", "Each plan's price, what it includes and the rates for more are shown before you buy. Prices are in US dollars and don't include VAT or similar taxes. Where we have to charge tax, we add it and show it before you pay."],
            ["Renewal.", "A plan is paid a month in advance, through Stripe, by card or another way it offers you at checkout. Plans run with the calendar month: your first payment is for the days left of it, and the plan renews on the 1st of every month until you cancel."],
            ["Usage.", "What you pay for a month of a plan comes back as included usage in it. It doesn't roll over. Usage above it is charged at the listed rates, up to your spend cap. We charge it to your payment method during the month, each time it reaches the plan's price or $100, whichever is less, and the rest when the month ends. At the cap, paid usage stops until you raise it or a new month starts."],
            ["Cancelling.", "Cancel any time from your billing page. The plan runs to the end of the month you've paid for, and isn't charged again."],
            ["Refunds.", "We don't refund a month that has started, or included usage you didn't use, except where the law or these terms say we must."],
            ["Late payment.", "If a payment fails or is taken back, your account drops to the free plan's limits at once, and what's running past them stops. Nothing is deleted because of that. We try the payment again, and your plan is back as soon as it's paid. You still owe what you used."],
            ["Price changes.", "We tell you by email at least 30 days before a price you pay goes up. If you don't want to pay it, cancel before it starts."],
          ]}
        />
      </>
    ),
  },
  {
    id: "consumers",
    title: "9. If you're a consumer",
    body: (
      <>
        <p>
          Consumers have rights under UK law that no contract can take away, including under the Consumer Rights Act 2015. If the law sees you as a consumer, nothing in these terms limits those rights, and where a term here conflicts with them, they win.
        </p>
        <p>
          They include the right to a digital service made with reasonable care and skill, and, for most things bought online, 14 days to change your mind and cancel. To cancel, tell us at <Mail />. Citizens Advice explains these rights at{" "}
          <A href="https://www.citizensadvice.org.uk/consumer/">citizensadvice.org.uk</A>.
        </p>
      </>
    ),
  },
  {
    id: "service",
    title: "10. The service, and changes to it",
    body: (
      <>
        <p>
          We run roll with reasonable care and skill. We don&apos;t promise that it&apos;s always up or free of faults, and there&apos;s no uptime guarantee unless we&apos;ve agreed one with you in writing. Things marked preview, beta or
          &ldquo;for now&rdquo; can change or go at any time.
        </p>
        <p>
          We improve roll all the time, and may change or stop parts of it. If we stop or seriously cut back something you pay for, we tell you at least 30 days before, unless security or the law means it can&apos;t wait, and refund what you&apos;ve
          paid for time you can&apos;t use.
        </p>
      </>
    ),
  },
  {
    id: "others",
    title: "11. Other people's services",
    body: (
      <p>
        You can connect roll to services we don&apos;t run, such as GitHub, Slack or an AI provider. Your agreement with them covers your use of them, and we aren&apos;t responsible for what they do. Disconnecting one stops roll using it.
      </p>
    ),
  },
  {
    id: "ip",
    title: "12. What's ours",
    body: (
      <p>
        roll, its name, its logo, its design and its software belong to us or to those who license them to us. You may use them as these terms allow, and nothing more passes to you. Open source software in roll comes under its own licence. If you send us
        an idea or feedback, we may use it without owing you anything.
      </p>
    ),
  },
  {
    id: "ending",
    title: "13. Suspending and ending",
    body: (
      <>
        <p>You can stop using roll at any time, and delete your account from your account page. Cancel a paid plan first.</p>
        <p>We may suspend or close your account, or stop something you run, if:</p>
        <List
          items={[
            "you seriously or repeatedly break these terms;",
            "what you run puts roll or other people at risk;",
            "you owe us money and haven't paid after a reminder;",
            "the law or a court tells us to.",
          ]}
        />
        <p>
          We tell you first and give you a chance to put it right, unless the harm can&apos;t wait or the law stops us. We may also close roll or end your account for another reason with at least 30 days&apos; notice, and then refund what you&apos;ve paid
          for time after it ends.
        </p>
        <p>
          Before your account ends, export what you want to keep. If we closed it, write to us within 30 days and we&apos;ll give you a copy of your data where the law allows it. What happens to your data after that is in the{" "}
          <A href="/legal/privacy#keeping">privacy policy</A> and the <A href="/legal/data-processing#end">data processing terms</A>. Sections 5, 12, 14, 15 and 17 stay in force.
        </p>
      </>
    ),
  },
  {
    id: "liability",
    title: "14. Our liability to you",
    body: (
      <>
        <p>
          <strong className="font-medium text-fg">Nothing in these terms limits liability</strong> for death or personal injury caused by negligence, for fraud or fraudulent misrepresentation, or for anything else the law doesn&apos;t let us limit.
        </p>
        <p>With that said, if you use roll for business:</p>
        <List
          items={[
            "neither of us is liable to the other for lost profit, revenue, business or goodwill, or for any indirect or consequential loss;",
            "each of us is liable to the other, for everything arising in any 12 months, up to the larger of £100 and what you paid us for roll in those 12 months. That limit doesn't apply to the fees you owe;",
            "terms that the law would add to this contract by itself, such as on quality or fitness for a purpose, are left out as far as the law allows.",
          ]}
        />
        <p>Neither of us is liable for a failure caused by something outside our reasonable control, as long as we do what we can to limit it.</p>
      </>
    ),
  },
  {
    id: "indemnity",
    title: "15. Claims because of what you do",
    body: (
      <p>
        If you use roll for business and someone brings a claim against us because of your content, or because you broke these terms or the law, you cover our reasonable losses and legal costs from it. We tell you about the claim promptly, let you help
        defend it, and don&apos;t settle it without asking you first.
      </p>
    ),
  },
  {
    id: "changes",
    title: "16. Changes to these terms",
    body: (
      <p>
        We may change these terms, for example when roll or the law changes. If a change matters to you, we tell you by email or in the dashboard at least 30 days before it takes effect, unless the law needs it sooner. If you don&apos;t agree, you can
        close your account before then, and we refund what you&apos;ve paid for time after it closes. Using roll after that date means you accept the new terms.
      </p>
    ),
  },
  {
    id: "law",
    title: "17. Law, disputes and the rest",
    body: (
      <>
        <p>
          The law of England and Wales covers these terms, and its courts decide disputes about them. If you&apos;re a consumer, you keep the protection of the law where you live, and in Scotland or Northern Ireland you can go to court there.
        </p>
        <p>
          Before going to court, please <A href="/legal#complaints">complain to us</A> first. Most things can be sorted out that way.
        </p>
        <p>
          If a court finds part of these terms invalid, the rest stays in force. If one of us doesn&apos;t enforce a term straight away, it can still do so later. You can&apos;t pass this contract to someone else without our agreement. We may pass it to a
          company that takes over roll, if your rights stay the same. Nobody else has rights under it. The contract is in English.
        </p>
      </>
    ),
  },
];

export function Terms() {
  return <LegalPage slug="terms" title="Terms of service" lede="What you and roll agree to when you use it." updated="1 January 2027" sections={SECTIONS} />;
}
