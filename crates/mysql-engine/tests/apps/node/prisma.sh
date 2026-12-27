set -e; rm -rf ~/apps/node/pr; mkdir -p ~/apps/node/pr; cd ~/apps/node/pr; export DATABASE_URL='mysql://prisma:app-pw@127.0.0.1:3307/prisma?connection_limit=1' PRISMA_HIDE_UPDATE_MESSAGE=1 CHECKPOINT_DISABLE=1
cat > schema.in <<'P'
generator client {
 provider = "prisma-client-js"
}
datasource db {
 provider = "mysql"
 url = env("DATABASE_URL")
}
model User { id Int @id @default(autoincrement())
 email String @unique
 name String? @db.VarChar(100)
 role Role @default(USER)
 score Float @default(0)
 balance Decimal @default(0) @db.Decimal(12,2)
 big BigInt @default(0)
 bin Bytes?
 meta Json?
 createdAt DateTime @default(now())
 updatedAt DateTime @updatedAt
 posts Post[] }
model Post { id String @id @default(cuid())
 title String
 body String? @db.Text
 published Boolean @default(false)
 author User @relation(fields: [authorId], references: [id], onDelete: Cascade)
 authorId Int
 tags Tag[]
 @@index([authorId, published])
 @@fulltext([title]) }
model Tag { id Int @id @default(autoincrement())
 name String @unique
 posts Post[] }
enum Role { USER ADMIN }
P
sed -E 's/ @@fulltext.*$/ }/; s/^(model|enum) (\w+) \{ /\1 \2 {\n /; s/^ (.*[^ ]) \}$/ \1\n}/; s/^ \}$/}/; s/USER ADMIN/USER\n ADMIN/; s/^(enum .*\{.*) \}$/\1\n}/' schema.in > schema.prisma; sed -i -E 's/^( ADMIN) \}/\1\n}/' schema.prisma
P=../node_modules/.bin/prisma
$P db push --skip-generate; $P migrate diff --from-empty --to-schema-datamodel schema.prisma --script > /dev/null
mkdir -p migrations/1_init; $P migrate diff --from-empty --to-schema-datamodel schema.prisma --script > migrations/1_init/migration.sql
$P migrate resolve --applied 1_init; sed -i 's/ name String? @db.VarChar(100)/ name String? @db.VarChar(120)\n nick String @default("n")/' schema.prisma
$P migrate dev --name second --skip-generate; $P migrate status; $P db pull --print > /dev/null; $P generate > /dev/null; $P migrate reset --force --skip-generate --skip-seed; $P migrate deploy
cat > run.cjs <<'P'
const { PrismaClient, Prisma } = require('@prisma/client'); const p = new PrismaClient();
(async () => {
 await p.user.create({ data: { email: 'a@x.io', name: 'A', meta: { a: [1] }, bin: Buffer.from([0, 255]), posts: { create: [{ id: 'p1', title: 't1', tags: { create: [{ name: 'x' }, { name: 'y' }] } }, { id: 'p2', title: 't2', published: true }] } } });
 await p.user.createMany({ data: [{ email: 'b@x.io' }, { email: 'c@x.io', role: 'ADMIN', score: 1.5, balance: '12.34' }], skipDuplicates: true });
 await p.user.findMany({ include: { posts: { include: { tags: true }, orderBy: { title: 'desc' } }, _count: { select: { posts: true } } }, where: { email: { contains: 'x.io' }, OR: [{ role: 'ADMIN' }, { posts: { some: { published: true } } }] }, take: 5, skip: 0, orderBy: [{ id: 'asc' }] });
 await p.user.findUnique({ where: { email: 'a@x.io' } }); await p.user.upsert({ where: { email: 'b@x.io' }, update: { name: 'B' }, create: { email: 'b@x.io' } });
 await p.user.update({ where: { id: 1 }, data: { score: { increment: 2 }, posts: { updateMany: { where: {}, data: { published: true } } } } });
 await p.user.aggregate({ _avg: { score: true }, _sum: { balance: true }, _count: true, _max: { createdAt: true } }); await p.user.groupBy({ by: ['role'], _count: { _all: true }, having: { score: { _avg: { gte: 0 } } }, orderBy: { role: 'asc' } });
 await p.user.findMany({ where: { meta: { path: '$.a[0]', equals: 1 } } }); await p.user.findMany({ cursor: { id: 1 }, take: 2, skip: 1, orderBy: { id: 'asc' } }); await p.post.count({ where: { author: { is: { role: 'USER' } } } });
 await p.$transaction([p.post.delete({ where: { id: 'p2' } }), p.tag.deleteMany({ where: { posts: { none: {} } } })]); await p.$transaction(async (t) => { await t.$queryRaw`SELECT * FROM User WHERE id = ${1} FOR UPDATE`; await t.user.delete({ where: { id: 1 } }); }, { isolationLevel: 'Serializable' });
 await p.user.create({ data: { email: 'b@x.io' } }).catch((e) => console.log(e.code)); await p.$disconnect(); console.log('OK');
})().catch((e) => { console.error(e); process.exit(1); });
P
node run.cjs
