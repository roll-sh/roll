import { useState } from "react";
import { FOCUS } from "../../nav-panels";
import { Part } from "../kit";
import { CASSANDRA } from "./mark";

/** What people know already, what makes a database like it, and the client they have with the address changed. */
const KNOWN: readonly { name: string; says: string; make: string; file: string; code: readonly (string | [string])[] }[] = [
  {
    name: "Cassandra",
    says: "Made to behave like Cassandra 5.0. Keep your driver and cqlsh.",
    make: "roll nosql create chat --dialect cassandra",
    file: "messages.py",
    code: [
      "cluster = Cluster(",
      ['    ["….nosql.us-east-1.roll.sh"], port=9042,'],
      "    auth_provider=PlainTextAuthProvider(user, password),",
      "    ssl_context=ssl.create_default_context(),",
      ['    ssl_options={"server_hostname": "….nosql.us-east-1.roll.sh"})'],
      "",
      "chat = cluster.connect(\"chat\")",
      "chat.execute(\"select * from messages where room = 'kitchen'\")",
    ],
  },
  {
    name: "ScyllaDB",
    says: "Made to behave like ScyllaDB 2026.3. Keep your driver and cqlsh.",
    make: "roll nosql create chat --dialect scylla",
    file: "messages.rs",
    code: [
      "let chat = SessionBuilder::new()",
      ['    .known_node("….nosql.us-east-1.roll.sh:9042")'],
      "    .user(user, password)",
      "    .tls_context(Some(tls))",
      "    .build()",
      "    .await?;",
      "",
      "chat.query_unpaged(\"select * from chat.messages where room = 'kitchen'\", ()).await?;",
    ],
  },
  {
    name: "DynamoDB",
    says: "The same database takes DynamoDB’s requests too. Keep the AWS SDK.",
    make: "roll nosql create chat --dialect scylla",
    file: "messages.ts",
    code: [
      "const chat = new DynamoDBClient({",
      ['  endpoint: "https://….nosql.us-east-1.roll.sh",'],
      '  region: "us-east-1",',
      "  credentials,",
      "});",
      "",
      "await chat.send(new QueryCommand({",
      '  TableName: "messages",',
      '  KeyConditionExpression: "room = :r",',
      '  ExpressionAttributeValues: { ":r": { S: "kitchen" } },',
      "}));",
    ],
  },
];

/** The three names people know it by, as big as they go, and each one's own code. */
export function Known() {
  const [at, setAt] = useState(0);
  const { says, make, file, code } = KNOWN[at];
  return (
    <Part at="middle" title="Which one do you know?" lede="roll’s NoSQL answers the way these do, so what you’ve written for one of them goes on working. The address is what changes.">
      <div className="pl-ns-known">
        <div role="group" aria-label="What you know already">
          {KNOWN.map(({ name }, i) => (
            <button key={name} type="button" aria-pressed={i === at} onClick={() => setAt(i)} className={FOCUS}>{name}</button>
          ))}
        </div>
        <div className="pl-ns-code">
          <p className="pl-ns-says" aria-live="polite">{says}</p>
          <p className="pl-ns-make"><i>$</i> {make}</p>
          <p className="pl-ns-file">{file}</p>
          <pre key={file} tabIndex={0} aria-label={file} className={`rise ${FOCUS}`}>{code.map((l, i) => (typeof l === "string" ? <span key={i}>{l || " "}</span> : <span key={i} data-new>{l[0]}</span>))}</pre>
        </div>
      </div>
      <div className="pl-ns-over">
        {CASSANDRA}
        <p><b>Have one running already?</b> This copies it over, and with <code>--every 24h</code> it’s copied again every day while you try things out.</p>
        <code>roll nosql import chat --from cql://reader:…@your-cluster:9042</code>
      </div>
    </Part>
  );
}
