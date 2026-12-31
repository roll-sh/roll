import type { ReactNode } from "react";

/** Something nobody should have seen: a marker goes over it when the copies are blacked out. */
const V = ({ children }: { children: string }) => <span className="sc-v">{children}</span>;

/** The first lines of the file everybody has by now. */
function Env({ lines = 3 }: { lines?: 1 | 2 | 3 }) {
  return (
    <div className="sc-env">
      <div>
        STRIPE_KEY=<V>sk_fake_pretend_0000</V>
      </div>
      {lines > 1 && (
        <div>
          DATABASE_PASSWORD=<V>not-a-password</V>
        </div>
      )}
      {lines > 2 && (
        <div>
          MAIL_TOKEN=<V>fake-mail-token</V>
        </div>
      )}
    </div>
  );
}

const File = ({ name, size = "1 KB" }: { name: string; size?: string }) => (
  <div className="sc-fl">
    {name}
    <span>{size}</span>
  </div>
);

function Sheet({ title, className = "", children }: { title?: string; className?: string; children: ReactNode }) {
  return (
    <div className={`sc-sheet ${className}`}>
      {title && <div className="sc-t">{title}</div>}
      <div className="sc-b">{children}</div>
    </div>
  );
}

export interface Copy {
  /** Where it lands, in percent of the desk, and on a phone. */
  at: readonly [number, number];
  phone: readonly [number, number];
  /** Its tilt and its stamp's, in degrees, and its width in px. */
  tilt: number;
  stampTilt?: number;
  width: number;
  /** How many more people have the key now. */
  people: number;
  stamp: string;
  /** The copy it was made from; the first is the one you sent. */
  from: number | null;
  what: ReactNode;
}

/** Where one .env file ends up, in the order it gets there. */
export const COPIES: readonly Copy[] = [
  { at: [79, 81], phone: [60, 82], tilt: -3, width: 330, people: 1, stamp: "sent to Sam", from: null, what: <div className="sc-cbub">sure, here you go<Env /></div> },
  { at: [15, 19], phone: [35, 11], tilt: -4, width: 340, people: 6, stamp: "mailed to 6 people", from: 0, what: <Sheet title="Fwd: Fwd: env file"><p>To: everyone@shop.example</p><Env /></Sheet> },
  {
    at: [45, 15], phone: [66, 25], tilt: 2, width: 320, people: 0, stamp: "in Downloads, 4 times", from: 1,
    what: (
      <>
        <Sheet className="sc-lap">
          <File name=".env" />
          <File name=".env (1)" />
          <File name=".env (2)" />
          <File name=".env final" />
          <Env lines={1} />
        </Sheet>
        <div className="sc-lapb" />
      </>
    ),
  },
  { at: [74, 21], phone: [34, 38], tilt: 5, width: 320, people: 2, stamp: "in a screenshot", from: 2, what: <div className="sc-shot"><Sheet title="Screenshot 09.14" className="sc-dk"><Env /></Sheet></div> },
  { at: [87, 50], phone: [66, 52], tilt: -7, width: 290, people: 11, stamp: "pasted in #general", from: 0, what: <div className="sc-cbub">does this still work?<Env lines={2} /></div> },
  { at: [13, 53], phone: [33, 63], tilt: 6, stampTilt: 4, width: 310, people: 1, stamp: "on a stick in a drawer", from: 2, what: <div className="sc-usb"><div className="sc-plug"><i /><i /></div><div className="sc-stick"><b>old stuff</b><Env lines={1} /></div></div> },
  { at: [62, 42], phone: [60, 38], tilt: -4, width: 300, people: 3, stamp: "left on the printer", from: 1, what: <Sheet className="sc-print"><Env /><br /><Env lines={1} /></Sheet> },
  { at: [37, 46], phone: [44, 90], tilt: 3, stampTilt: 3, width: 320, people: 4, stamp: "in ticket 212", from: 4, what: <Sheet title="Payments are broken"><p>Here is my config:</p><Env lines={2} /></Sheet> },
  { at: [22, 83], phone: [66, 67], tilt: -6, width: 320, people: 9, stamp: "in the wiki", from: 4, what: <Sheet title="How to set up your laptop"><p>Step 1. Copy this:</p><Env /></Sheet> },
  { at: [93, 78], phone: [20, 86], tilt: 8, stampTilt: 6, width: 220, people: 1, stamp: "photo on a phone", from: 3, what: <Sheet className="sc-phone"><Env lines={2} /></Sheet> },
  { at: [50, 84], phone: [50, 60], tilt: 4, width: 310, people: 5, stamp: "sent to the agency", from: 1, what: <Sheet title="shop-final-v2.zip"><File name="README" size="3 KB" /><File name=".env" /><Env lines={1} /></Sheet> },
  { at: [63, 66], phone: [48, 74], tilt: -8, width: 300, people: 2, stamp: "in the first commit", from: 5, what: <Sheet title="first commit"><Env /></Sheet> },
];

/** Everybody who has the key once every copy is out: whoever got one, and you. */
export const EVERYBODY = 1 + COPIES.reduce((n, c) => n + c.people, 0);
