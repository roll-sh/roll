import { openHref } from "@/components/resource/address";
import { ForIamUser } from "@/components/storage/console";
import { createFileRoute } from "@tanstack/react-router";
import { StorageBucket } from "@/components/storage/bucket";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/dashboard/storage/$bucket")({
  head: ({ params }) => pageHead({ title: `${params.bucket} · Storage` }),
  component: function StorageBucketPage() {
    const { bucket } = Route.useParams();
    return (
      <ForIamUser to={openHref(`bucket:${bucket}`)}>
        <StorageBucket key={bucket} name={bucket} />
      </ForIamUser>
    );
  },
});
