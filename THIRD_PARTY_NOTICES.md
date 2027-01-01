# Third-party notices

roll is under the Apache License 2.0 ([LICENSE](LICENSE)). The software and data below come from
others and stay under their own licences. This lists what's in this repository; the packages roll
depends on (`Cargo.lock`, `pnpm-lock.yaml`) carry their own licences.

A file that is copied or ported says so at its top. When you add one, keep its notice and add it here.

## Code

| what | where | licence |
| --- | --- | --- |
| Apache Cassandra (ported) | `crates/nosql-*`, `crates/roll-cli/src/nosql` | Apache-2.0, each crate's `NOTICE` |
| Apache Lucene (ported) | `crates/search-*` | Apache-2.0, [text](licenses/lucene.txt), [notice](licenses/lucene-notice.txt) |
| Apache Commons Codec (ported, with its rules) | `crates/search-analysis/src/phonetic`, `crates/pg-engine/src/ext/fuzzystrmatch` (Metaphone and Double Metaphone) | Apache-2.0, [notice](licenses/commons-codec-notice.txt) |
| T3 Code (ported) | `crates/agent-host`, `apps/dashboard/src/components/agents`, `apps/dashboard/src/lib` | MIT, [text](licenses/t3code.txt) |
| CLIProxyAPI (ported) | `crates/model-gateway` | MIT, [text](licenses/cliproxyapi.txt) |
| Valkey (ported, with its command table and docs) | `crates/redis-engine` | BSD-3-Clause, [text](crates/redis-engine/LICENSE-BSD-VALKEY) |
| big-math (ported) | `crates/nosql-engine/src/functions/bigdec.rs` | MIT, [text](licenses/big-math.txt) |
| musl (ported; in pg-engine its character classes) | `crates/redis-engine/src/musl_math.rs`, `crates/pg-engine/src/types/collation` | MIT, [text](licenses/musl.txt) |
| fdlibm (ported) | `crates/search-painless/src/fdlibm.rs` | Sun's permissive notice, [text](licenses/fdlibm.txt) |
| Snowball | `crates/snowball`, `crates/search-analysis/src/stem/sb`, `crates/pg-snowball` | BSD-3-Clause, [text](crates/snowball/COPYING) and [text](crates/pg-snowball/COPYING) |
| Lua 5.1, with cjson, cmsgpack, struct, bit and fpconv | `crates/redis-lua/lua` | MIT and BSD-2-Clause, `COPYRIGHT` and each file |
| Lua 5.4 | `crates/nosql-lua/lua` | MIT, [text](crates/nosql-lua/lua/COPYRIGHT) |
| PostgreSQL 18.6 (ported, with its extensions' scripts, catalog data, messages and parts of its regression tests) | `crates/pg-engine` | PostgreSQL, [text](licenses/postgresql.txt); [notices of single files](licenses/postgresql-parts.txt) |
| Henry Spencer's regular expressions, as PostgreSQL and Tcl have them (ported, with their tests) | `crates/pg-engine/src/types/regex`, `crates/pg-engine/tests/sql/regex_tcl.sql` | Spencer's and Tcl's notices, [text](licenses/spencer-tcl-regex.txt) |
| pgvector 0.8.7 (ported, with its scripts) | `crates/pg-engine/src/ext/vector`, `crates/pg-engine/src/ext/files` | PostgreSQL, [text](licenses/pgvector.txt) |
| libpg_query's deparser (ported) | `crates/pg-engine/src/sql/deparse` | BSD-3-Clause, [text](licenses/libpg-query.txt) |
| libxml2 2.13 (ported) | `crates/pg-engine/src/types/xml` | MIT, [text](licenses/libxml2.txt) |
| libxslt 1.1.43 (ported) | `crates/pg-engine/src/ext/xslt` | MIT, [text](licenses/libxslt.txt) |
| sqlite-vec 0.1.9 (patched) | `crates/sqlite-worker/vendor/sqlite-vec` | MIT or Apache-2.0, [text](licenses/sqlite-vec.txt) |
| crossbeam-skiplist (patched) | `vendor/crossbeam-skiplist` | MIT or Apache-2.0, texts beside it |
| kafka-protocol (patched) | `vendor/kafka-protocol` | MIT or Apache-2.0, texts beside it |
| russh (patched) | `vendor/russh` | Apache-2.0 |
| axe-core | `crates/roll-previews/vendor/axe-core` | MPL-2.0, [text](crates/roll-previews/vendor/axe-core/LICENSE) |
| pulldown-latex's stylesheet | `apps/dashboard/src/globals.css` | MIT, [text](licenses/pulldown-latex.txt) |

## Data, fonts and icons

| what | where | licence |
| --- | --- | --- |
| Lucene's dictionaries, from IPADIC, mecab-ko-dic and others; dict_uk's Ukrainian dictionary | `crates/search-analysis/src` (sources in `docs/search/architecture.md`, "Language analysis data") | Apache-2.0, and IPADIC's terms in [Lucene's notice](licenses/lucene-notice.txt) |
| ICU's dictionaries, normalization data and break rules | `crates/search-analysis/src/icu/data` | Unicode-3.0, [text](licenses/icu.txt) |
| Unicode's and ICU's character data; ICU 78.1 itself, which the build downloads | `crates/pg-engine/src/types`, `crates/pg-icu` | Unicode-3.0, [text](licenses/icu.txt) |
| Unicode's collation tables (UCA 4.0.0, 5.2.0, 9.0.0) and case data; the languages' rules of CLDR 30 and, for Japanese and Chinese, 33.1 | `crates/mysql-types/src/data`, `crates/mysql-types/tools/languages.txt` | Unicode-3.0, [text](licenses/icu.txt) |
| IANA time zone database 2026d | `crates/pg-engine/src/types/tz/zoneinfo.bin.zst` | public domain |
| PostgreSQL's stop words, sample dictionaries and `unaccent.rules` | `crates/pg-engine/src/types/tsearch/data` | PostgreSQL, [text](licenses/postgresql.txt); the stop words are Snowball's |
| Public Suffix List | `crates/roll-secrets/assets`, `crates/search-es/assets` | MPL-2.0, [text](licenses/mpl-2.0.txt) |
| uap-core's user agent patterns | `crates/search-es/assets` | Apache-2.0 |
| Elasticsearch's and OpenSearch's REST API specs | `crates/search-es/spec` | Apache-2.0, texts beside them |
| Elasticsearch's client tests | `crates/search-yaml/suites/clients-tests` | Apache-2.0, text beside them |
| Geist | `apps/dashboard/src/assets/Geist-Regular.ttf` | OFL-1.1, [text](licenses/geist-font.txt) |
| Lobe Icons | `apps/dashboard/src/components/agents/account-logos.tsx` | MIT, [text](licenses/lobe-icons.txt) |
| [selfh.st/icons](https://github.com/selfhst/icons) by selfh.st: Microsoft Entra, unchanged | `apps/dashboard/src/components/resource/secrets/marks.tsx` | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) |
| Simple Icons | `apps/dashboard/src/components/agents` | CC0-1.0 |
| [theSVG](https://github.com/glincker/thesvg): Confluent's sign | `apps/dashboard/src/components/resource/secrets/marks.tsx` | MIT, [text](licenses/thesvg.txt) |

Names and logos of other products belong to their owners. The Apache License gives no right to use
roll's name or marks either (section 6).
