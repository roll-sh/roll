-- Hex payloads send literal CR, LF and CRLF through the golden harness.
CREATE TABLE cp (id int, v text);
-- CR-only rows. A backslash escapes the next physical newline in text mode.
COPY cp FROM STDIN;
\binary 3109610d3209620d
\.
COPY cp FROM STDIN;
3	first\
second
4	\303\251
5	\xe2\202\xac
\.
COPY cp FROM STDIN;
6	ok
7	\000
\.
COPY cp FROM STDIN (ON_ERROR ignore);
8	\xFF
\.
COPY cp FROM STDIN (NULL '\xFF');
9	\xFF
\.
-- A skipped header is not decoded. The A in a hex escape is not a delimiter.
COPY cp FROM STDIN (HEADER, DELIMITER 'A');
badA\xFF
14A\x4Abc
\.
-- Mixed line endings fail the entire COPY, even after a header.
COPY cp FROM STDIN (FORMAT csv, HEADER MATCH);
\binary 69642c760d0a31302c780a
\.
COPY cp FROM STDIN;
\binary 313109610a313209620d0a
\.
-- The CR inside the first quoted field counts toward the error line number.
COPY cp FROM STDIN (FORMAT csv);
\binary 31332c22610d62220d0a782c630d0a
\.
SELECT id, encode(convert_to(v, 'UTF8'), 'hex') FROM cp ORDER BY id;
