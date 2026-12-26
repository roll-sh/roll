-- Metaphone against 18.6: words for each rule, the limits, and hashes over many more.
CREATE EXTENSION fuzzystrmatch;
SELECT w, metaphone(w, 20), metaphone(w, 4), metaphone(w, 1)
  FROM unnest(ARRAY['', ' ', '123', 'a', 'aeon', 'aerial', 'gnome', 'knight', 'pneumatic', 'wrack', 'who', 'when', 'wa', 'wb', 'Xavier', 'xx', ' x',
    'lamb', 'amber', 'tomb', 'bobby', 'cia', 'special', 'science', 'scia', 'city', 'chaos', 'chrome', 'school', 'schwa', 'aschwa', 'back', 'accident', 'cc',
    'edge', 'edgy', 'dgya', 'badge', 'adder', 'gem', 'egg', 'eggy', 'agn', 'signed', 'agner', 'align', 'gh', 'laugh', 'bough', 'though', 'haught', 'hugh', 'night', 'berghof', 'aghast',
    'aha', 'ahead', 'shah', 'asia', 'fusion', 'ship', 'miss', 'nation', 'tia', 'match', 'attic', 'thumb', 'tth', 'queen', 'vivid', 'away', 'yes', 'by', 'exact', 'zebra', 'pizza',
    'phone', 'O''Brien', 'mb s', 'a-gn-e', 'naïve', 'gné', 'Ça', 'Я', '日本語', 'Thompson'])
       WITH ORDINALITY AS t(w, i) ORDER BY i;
SELECT metaphone(NULL, 4), metaphone('a', NULL);
SELECT metaphone('', 0), metaphone('', 256);
SELECT metaphone('abc', 0);
SELECT metaphone('123', -1);
SELECT metaphone('abc', 256);
SELECT metaphone(repeat('a', 256), 4);
SELECT metaphone(repeat('é', 128), 0);
SELECT length(metaphone(repeat('xat', 85), 255));
WITH g(s) AS (SELECT unnest(string_to_array('a,e,i,o,u,y,b,c,d,f,g,h,j,k,l,m,n,p,q,r,s,t,v,w,x,z,ae,gn,gned,kn,pn,wr,wh,mb,cia,ch,chr,sch,schw,sce,tch,dg,dge,dgy,gh,agh,bagh,dough,haagh,sh,sio,sia,th,tth,tia,tio,ph,ck,''é, ,-', ','))),
     w(s) AS (SELECT a.s || b.s FROM g a, g b UNION ALL SELECT a.s || c.s || b.s FROM g a, g b, (VALUES ('a'), ('ie'), ('s'), ('g'), ('c'), (' ')) c(s))
SELECT count(*), md5(string_agg(metaphone(s, 40), ',' ORDER BY s COLLATE "C")), md5(string_agg(metaphone(s, 3), ',' ORDER BY s COLLATE "C")) FROM w;
DROP EXTENSION fuzzystrmatch;
