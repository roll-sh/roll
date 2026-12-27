// For `prisma migrate diff`, which says nothing, and exits with 0, without an address. (Nothing is opened there.)
export default { schema: "schema.prisma", datasource: { url: "file:unused.db" } };
