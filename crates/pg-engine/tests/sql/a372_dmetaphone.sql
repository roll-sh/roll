-- Double Metaphone against 18.6: a word for each rule, and hashes over many more.
CREATE EXTENSION fuzzystrmatch;
SELECT w, dmetaphone(w), dmetaphone_alt(w)
  FROM unnest(ARRAY['', ' ', 'a', 'J', 'aj', 'gnome', 'knight', 'pneumatic', 'wrack', 'psalm',
    'Bobby', 'Caesar', 'Chianti', 'bacher', 'Michael', 'character', 'chorus', 'chore', 'architect', 'orchid', 'McHugh',
    'church', 'Czerny', 'Lewicz', 'focaccia', 'accident', 'success', 'bacchus', 'McClellan', 'back', 'cio', 'city', 'mac caffrey',
    'edge', 'Edgar', 'width', 'ghost', 'ghi', 'laugh', 'bough', 'hugh', 'tough', 'signed', 'agnes', 'tagliaro', 'gyro', 'gem',
    'danger', 'ranger', 'van gent', 'schget', 'agier', 'agier ', 'agiere', 'biaggi', 'baggage', 'aha', 'ahb', 'Jose', 'San Jacinto', 'Yankelovich',
    'bajador', 'ajkl', 'hajj', 'cabrillo', 'gallegos', 'balle', 'thumb', 'number', 'hammer', 'Campbell', 'phone', 'iraq', 'rogier', 'hochmeier',
    'island', 'sugar', 'Sholz', 'Sheila', 'Asia', 'Slavosia', 'Smith', 'Szabo', 'school', 'schooner', 'schermerhorn', 'schenker', 'schlep', 'schwa', 'science',
    'artois', 'resnais', 'nation', 'match', 'Thomas', 'thumb', 'attorney', 'Vivian', 'Wasserman', 'Uomo', 'Womo', 'who', 'Arnow', 'Filipowicz', 'Witz', 'Wicz', 'Wiczek',
    'Xavier', 'breaux', 'exact', 'Zhao', 'pizza', 'Pozner', 'Kowalzi', 'O''Brien', 'naïve', 'Ça', 'garçon', 'muñoz', 'Я', 'Ǻ', '日本語', '1234'])
       WITH ORDINALITY AS t(w, i) ORDER BY i;
SELECT dmetaphone(NULL), dmetaphone_alt(NULL);
SELECT length(dmetaphone(repeat('Schwarzenegger', 1000)));
-- every pair of the rules' letter groups, and triples with a few of them
WITH g(s) AS (SELECT unnest(string_to_array('a,e,i,o,u,y,b,c,d,f,g,h,j,k,l,m,n,p,q,r,s,t,v,w,x,z,gn,kn,pn,wr,ps,ch,chia,ach,bacher,caesar,chae,harac,hor,chore,orches,cz,wicz,cia,cc,uccee,ck,ci,ce,hu,dg,gh,gli,ges,ger,danger,rgy,ogy,aggi,van ,sch,get,gier,ier,jose,san ,ll,illo,alle,as,umb,er,ph,mer,isl,sugar,sh,heim,sio,sian,sz,sc,ais,tion,tch,th,tth,om,wh,ewski,witz,iaux,zh,zzo,ç,ñ, ', ','))),
     w(s) AS (SELECT a.s || b.s FROM g a, g b UNION ALL SELECT a.s || c.s || b.s FROM g a, g b, (VALUES ('a'), ('ie'), ('s'), ('g'), ('c'), (' ')) c(s))
SELECT count(*), md5(string_agg(dmetaphone(s), ',' ORDER BY s COLLATE "C")), md5(string_agg(dmetaphone_alt(s), ',' ORDER BY s COLLATE "C")) FROM w;
DROP EXTENSION fuzzystrmatch;
