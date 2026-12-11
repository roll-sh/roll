/** How code connects to a Postgres branch, per tool (Neon's Connect dialog): each takes the URI whole. */
export const PG_SNIPPETS = ["psql", "node", "python", "go", "prisma"] as const;
export type PgSnippet = (typeof PG_SNIPPETS)[number];

export const PG_SNIPPET_LABEL: Record<PgSnippet, string> = { psql: "psql", node: "Node.js (pg)", python: "Python (psycopg)", go: "Go (pgx)", prisma: "Prisma" };

/** The snippet for `kind`, with `uri` in it (masked or whole, as the caller shows it). */
export function pgSnippet(kind: PgSnippet, uri: string): string {
  switch (kind) {
    case "psql":
      return `psql "${uri}"`;
    case "node":
      return `import pg from "pg";\n\nconst pool = new pg.Pool({ connectionString: process.env.DATABASE_URL });\nconst { rows } = await pool.query("select now()");\n\n// DATABASE_URL=${uri}`;
    case "python":
      return `import os, psycopg\n\nwith psycopg.connect(os.environ["DATABASE_URL"]) as conn:\n    print(conn.execute("select now()").fetchone())\n\n# DATABASE_URL=${uri}`;
    case "go":
      return `conn, err := pgx.Connect(ctx, os.Getenv("DATABASE_URL"))\n// DATABASE_URL=${uri}`;
    case "prisma":
      return `// schema.prisma\ndatasource db {\n  provider = "postgresql"\n  url      = env("DATABASE_URL")\n}\n\n# .env\nDATABASE_URL="${uri}"`;
  }
}
