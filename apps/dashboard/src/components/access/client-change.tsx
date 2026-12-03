import { clientValue, type ClientChange } from "@/lib/access-api";

/**
 * What an OAuth client says now against what its person consented to, field by field
 * (docs/permissions.md, "When a client changes"): public metadata only.
 */
export function ClientDiff({ change }: { change: ClientChange }) {
  return (
    <table className="mt-3 w-full table-fixed border-collapse text-left text-[12px]">
      <thead className="text-subtle">
        <tr>
          <th className="w-40 py-1 pr-3 font-normal">Field</th>
          <th className="py-1 pr-3 font-normal">When you consented</th>
          <th className="py-1 font-normal">Now</th>
        </tr>
      </thead>
      <tbody className="divide-y divide-line font-mono text-[11px]">
        {change.fields.map((f) => (
          <tr key={f} className="align-top">
            <td className="py-1.5 pr-3 text-muted">{f}</td>
            <td className="whitespace-pre-wrap break-all py-1.5 pr-3 text-subtle">{clientValue(change.was[f])}</td>
            <td className="whitespace-pre-wrap break-all py-1.5 text-fg">{clientValue(change.now[f])}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}
