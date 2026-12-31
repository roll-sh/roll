-- A word of the grammar for a built-in type is no type's name when it is quoted: DROP TYPE IF EXISTS "boolean" has nothing to drop (Npgsql's tests).
DROP TYPE IF EXISTS "boolean" CASCADE;
DROP TYPE "boolean";
DROP TYPE boolean;
DROP TYPE IF EXISTS bool;
DROP TYPE IF EXISTS "integer", "character varying", "timestamp with time zone";
DROP TYPE IF EXISTS "timestamp";
DROP TYPE "char";
DROP TYPE "double precision"[];
DROP DOMAIN IF EXISTS "boolean";
CREATE TYPE "boolean" AS ENUM ('a');
CREATE DOMAIN "integer" AS text;
DROP DOMAIN "integer";
DROP TYPE "boolean";
SELECT count(*) FROM pg_type WHERE typname IN ('boolean', 'integer');
