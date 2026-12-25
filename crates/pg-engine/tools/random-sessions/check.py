"""What a server's catalogs and rows say after a schedule (look), what is broken in them, and writes to every table (use)."""
import re
CAT=[
"SELECT c.oid::regclass, relkind, relnamespace::regnamespace, reloptions, relacl, relrowsecurity, relreplident, relpersistence, relchecks, pg_get_userbyid(relowner), obj_description(c.oid,'pg_class'), pg_get_expr(relpartbound,c.oid) FROM pg_class c WHERE c.oid>=16384 AND relnamespace NOT IN (SELECT oid FROM pg_namespace WHERE nspname~'^pg_') ORDER BY 1::text",
"SELECT a.attrelid::regclass, attnum, CASE WHEN attisdropped THEN 'dropped' ELSE attname END, CASE WHEN NOT attisdropped THEN format_type(atttypid,atttypmod) END, attnotnull, attisdropped, attstattarget, attgenerated, attidentity, attstorage, attoptions, attislocal, attinhcount, CASE WHEN NOT attisdropped THEN attacl END, CASE WHEN NOT attisdropped THEN col_description(attrelid,attnum) END, (SELECT pg_get_expr(adbin,adrelid) FROM pg_attrdef WHERE adrelid=attrelid AND adnum=attnum) FROM pg_attribute a JOIN pg_class c ON c.oid=attrelid WHERE c.oid>=16384 AND attnum>0 AND relkind<>'i' AND relkind<>'t' ORDER BY 1::text,2",
"SELECT conrelid::regclass, contypid::regtype, conname, contype, convalidated, conislocal, coninhcount, condeferrable, pg_get_constraintdef(oid) FROM pg_constraint WHERE oid>=16384 ORDER BY 1::text,2::text,3",
"SELECT indexrelid::regclass, indrelid::regclass, indisvalid, indisclustered, indisreplident, pg_get_indexdef(indexrelid), (SELECT inhparent::regclass FROM pg_inherits WHERE inhrelid=indexrelid) FROM pg_index WHERE indexrelid>=16384 AND indrelid::regclass::text !~ 'pg_toast' ORDER BY 1::text",
"SELECT tgrelid::regclass, tgname, pg_get_triggerdef(oid) FROM pg_trigger WHERE NOT tgisinternal ORDER BY 1::text,2",
"SELECT tgrelid::regclass, count(*) FROM pg_trigger WHERE tgisinternal GROUP BY 1 ORDER BY 1::text",
"SELECT polrelid::regclass, polname, pg_get_expr(polqual,polrelid) FROM pg_policy ORDER BY 1::text,2",
"SELECT stxname, stxstattarget, pg_get_statisticsobjdef(oid) FROM pg_statistic_ext ORDER BY 1",
"SELECT c.oid::regclass, pg_get_viewdef(c.oid) FROM pg_class c WHERE relkind IN ('v','m') AND c.oid>=16384 ORDER BY 1::text",
"SELECT rulename, pg_get_ruledef(oid) FROM pg_rewrite WHERE oid>=16384 AND rulename<>'_RETURN' ORDER BY 1",
"SELECT inhrelid::regclass, inhparent::regclass, inhseqno FROM pg_inherits ORDER BY 1::text,3",
"SELECT oid::regprocedure, proconfig, proacl, prosrc, proisstrict, pronamespace::regnamespace FROM pg_proc WHERE oid>=16384 ORDER BY 1::text",
"SELECT oid::regtype, typtype, typnamespace::regnamespace, typdefault, typnotnull FROM pg_type WHERE oid>=16384 AND typtype IN ('e','d','c') ORDER BY 1::text",
"SELECT enumtypid::regtype, enumlabel, enumsortorder FROM pg_enum ORDER BY 1::text,3",
"SELECT seqrelid::regclass, seqstart, seqincrement, seqtypid::regtype FROM pg_sequence ORDER BY 1::text",
"SELECT nspname, nspacl FROM pg_namespace WHERE oid>=16384 ORDER BY 1",
"SELECT pg_get_userbyid(defaclrole), defaclobjtype, defaclacl FROM pg_default_acl ORDER BY 2",
"SELECT pubname, pubinsert, pubupdate, (SELECT string_agg(prrelid::regclass||coalesce(prattrs::text,''),' ' ORDER BY prrelid::regclass::text) FROM pg_publication_rel WHERE prpubid=p.oid), (SELECT string_agg(pnnspid::regnamespace::text,' ') FROM pg_publication_namespace WHERE pnpubid=p.oid) FROM pg_publication p"]
DANG=[('class ns',"SELECT relname FROM pg_class c WHERE NOT EXISTS (SELECT FROM pg_namespace WHERE oid=relnamespace)"),
('class owner',"SELECT relname FROM pg_class c WHERE NOT EXISTS (SELECT FROM pg_roles WHERE oid=relowner)"),
('proc ns',"SELECT proname FROM pg_proc WHERE oid>=16384 AND NOT EXISTS (SELECT FROM pg_namespace WHERE oid=pronamespace)"),
('type ns',"SELECT typname FROM pg_type WHERE oid>=16384 AND NOT EXISTS (SELECT FROM pg_namespace WHERE oid=typnamespace)"),
('att type',"SELECT attrelid::regclass, attname, atttypid FROM pg_attribute WHERE attrelid>=16384 AND NOT attisdropped AND NOT EXISTS (SELECT FROM pg_type y WHERE y.oid=atttypid)"),
('att twice',"SELECT attrelid::regclass, attname FROM pg_attribute WHERE NOT attisdropped GROUP BY 1,2 HAVING count(*)>1"),
('con rel',"SELECT conname FROM pg_constraint WHERE conrelid<>0 AND NOT EXISTS (SELECT FROM pg_class WHERE oid=conrelid)"),
('fk ref',"SELECT conname FROM pg_constraint WHERE contype='f' AND NOT EXISTS (SELECT FROM pg_class WHERE oid=confrelid)"),
('fk index',"SELECT conrelid::regclass, conname FROM pg_constraint k WHERE contype='f' AND NOT EXISTS (SELECT FROM pg_index i WHERE i.indrelid=confrelid AND indisunique AND (SELECT array_agg(x::int ORDER BY x::int) FROM unnest((string_to_array(i.indkey::text,' '))[1:i.indnkeyatts]) x)=(SELECT array_agg(x::int ORDER BY x::int) FROM unnest(confkey) x))"),
('fk type',"SELECT conrelid::regclass, conname, a.atttypid::regtype, b.atttypid::regtype FROM pg_constraint k JOIN pg_attribute a ON a.attrelid=conrelid AND a.attnum=conkey[1] JOIN pg_attribute b ON b.attrelid=confrelid AND b.attnum=confkey[1] WHERE contype='f' AND (a.attisdropped OR b.attisdropped)"),
('trig fn',"SELECT tgname FROM pg_trigger WHERE NOT EXISTS (SELECT FROM pg_proc WHERE oid=tgfoid)"),
('trig rel',"SELECT tgname FROM pg_trigger WHERE NOT EXISTS (SELECT FROM pg_class WHERE oid=tgrelid)"),
('inh',"SELECT inhrelid FROM pg_inherits WHERE NOT EXISTS (SELECT FROM pg_class WHERE oid=inhrelid) OR NOT EXISTS (SELECT FROM pg_class WHERE oid=inhparent)"),
('inh col',"SELECT inhrelid::regclass, p.attname FROM pg_inherits JOIN pg_attribute p ON p.attrelid=inhparent AND p.attnum>0 AND NOT p.attisdropped JOIN pg_class c ON c.oid=inhparent AND relkind IN ('r','p') LEFT JOIN pg_attribute k ON k.attrelid=inhrelid AND k.attname=p.attname AND NOT k.attisdropped WHERE k.attname IS NULL OR k.atttypid<>p.atttypid OR (p.attnotnull AND NOT k.attnotnull)"),
('inh check',"SELECT inhrelid::regclass, p.conname FROM pg_inherits JOIN pg_constraint p ON p.conrelid=inhparent AND p.contype='c' AND NOT connoinherit WHERE NOT EXISTS (SELECT FROM pg_constraint k WHERE k.conrelid=inhrelid AND k.conname=p.conname AND k.contype='c')"),
('part index',"SELECT h.inhrelid::regclass, i.indexrelid::regclass FROM pg_index i JOIN pg_class c ON c.oid=i.indrelid AND c.relkind='p' JOIN pg_inherits h ON h.inhparent=i.indrelid WHERE NOT EXISTS (SELECT FROM pg_index x JOIN pg_inherits p ON p.inhrelid=x.indexrelid WHERE x.indrelid=h.inhrelid AND p.inhparent=i.indexrelid)"),
('part trig',"SELECT h.inhrelid::regclass, g.tgname FROM pg_trigger g JOIN pg_class c ON c.oid=g.tgrelid AND c.relkind='p' JOIN pg_inherits h ON h.inhparent=c.oid WHERE NOT g.tgisinternal AND tgtype&1=1 AND NOT EXISTS (SELECT FROM pg_trigger k WHERE k.tgrelid=h.inhrelid AND k.tgparentid=g.oid)"),
('pub rel',"SELECT prrelid FROM pg_publication_rel WHERE NOT EXISTS (SELECT FROM pg_class WHERE oid=prrelid)"),
('stat rel',"SELECT stxname FROM pg_statistic_ext WHERE NOT EXISTS (SELECT FROM pg_class WHERE oid=stxrelid)"),
('attrdef dep',"SELECT classid::regclass, objid, refclassid::regclass, refobjid FROM pg_depend d WHERE refobjid>=16384 AND ((refclassid='pg_class'::regclass AND NOT EXISTS (SELECT FROM pg_class WHERE oid=refobjid)) OR (refclassid='pg_proc'::regclass AND NOT EXISTS (SELECT FROM pg_proc WHERE oid=refobjid)) OR (refclassid='pg_type'::regclass AND NOT EXISTS (SELECT FROM pg_type WHERE oid=refobjid)) OR (refclassid='pg_namespace'::regclass AND NOT EXISTS (SELECT FROM pg_namespace WHERE oid=refobjid)))"),
('seq owner',"SELECT objid::regclass FROM pg_depend WHERE deptype IN ('a','i') AND classid='pg_class'::regclass AND refclassid='pg_class'::regclass AND refobjid>=16384 AND NOT EXISTS (SELECT FROM pg_class WHERE oid=refobjid)")]
def E(r): return r is None or any(x.startswith('ERR') for x in r)
def look(c):
    """(state lines, problems)"""
    st=[];bad=[]
    for i,q in enumerate(CAT):
        r=c.q(q,20)
        if E(r): bad.append('catalog query %d: %s'%(i,r))
        st+=['c%d %s'%(i,x) for x in r or []]
    for n,q in DANG:
        r=c.q(q,20)
        if r: bad.append('%s: %s'%(n,r[:3]))
    tabs=c.q("SELECT quote_ident(nspname)||'.'||quote_ident(relname), relkind, c.oid FROM pg_class c JOIN pg_namespace n ON n.oid=relnamespace WHERE c.oid>=16384 AND relkind IN ('r','p','v','m') AND nspname !~ '^pg_' ORDER BY 1")
    for l in tabs:
        t,k,o=l.split('|'); r=c.q('SELECT * FROM %s x ORDER BY x::text'%t,20); st+=['d %s %s'%(t,x) for x in r or ['none']]
        if E(r): bad.append('read %s: %s'%(t,r)); continue
        for col in c.q("SELECT quote_ident(attname) FROM pg_attribute WHERE attrelid=%s AND attnum>0 AND NOT attisdropped ORDER BY attnum"%o):
            r=c.q('SELECT %s FROM %s ORDER BY 1'%(col,t),20); st.append('v %s.%s %s'%(t,col,r))
            if E(r): bad.append('read %s.%s: %s'%(t,col,r))
        if k=='r' and c.q("SELECT 1 FROM pg_class WHERE oid=%s AND relispartition"%o):
            r=c.q("SELECT coalesce(pg_get_partition_constraintdef(%s),'true')"%o); n=c.q('SELECT * FROM %s WHERE NOT (%s)'%(t,r[0]),20)
            if n: bad.append('rows of %s outside its partition: %s'%(t,n[:3]))
    for l in c.q("SELECT conrelid::regclass, conname, pg_get_expr(conbin,conrelid) FROM pg_constraint WHERE contype='c' AND convalidated AND conrelid<>0"):
        t,n,e=l.split('|',2); r=c.q('SELECT count(*) FROM %s WHERE NOT (%s)'%(t,e))
        if r!=['0']: bad.append('check %s of %s violated: %s'%(n,t,r))
    for l in c.q("SELECT attrelid::regclass, quote_ident(attname) FROM pg_attribute JOIN pg_class c ON c.oid=attrelid WHERE attnotnull AND NOT attisdropped AND attnum>0 AND c.oid>=16384 AND relkind='r'"):
        t,a=l.split('|'); r=c.q('SELECT count(*) FROM ONLY %s WHERE %s IS NULL'%(t,a))
        if r!=['0']: bad.append('null in %s.%s: %s'%(t,a,r))
    for l in c.q("SELECT conrelid::regclass, conname, confrelid::regclass, (SELECT quote_ident(attname) FROM pg_attribute WHERE attrelid=conrelid AND attnum=conkey[1]), (SELECT quote_ident(attname) FROM pg_attribute WHERE attrelid=confrelid AND attnum=confkey[1]) FROM pg_constraint WHERE contype='f' AND convalidated"):
        t,n,r_,a,b=l.split('|'); r=c.q('SELECT x.%s FROM %s x WHERE %s IS NOT NULL AND NOT EXISTS (SELECT FROM %s y WHERE y.%s=x.%s)'%(a,t,a,r_,b,a))
        if r: bad.append('orphans of %s %s: %s'%(t,n,r[:3]))
    for l in c.q("SELECT x.indexrelid::regclass, x.indrelid::regclass, x.indisunique, x.indnkeyatts, coalesce(pg_get_expr(indpred,indrelid),'true'), pg_get_indexdef(x.indexrelid,1,false) FROM pg_index x JOIN pg_class c ON c.oid=indexrelid WHERE x.indexrelid>=16384 AND c.relkind='i' AND indisvalid AND x.indrelid::regclass::text !~ 'pg_toast'"):
        ix,t,u,n,p,k=l.split('|'); w='(%s) AND (%s) IS NOT NULL'%(p,k)
        c.q("SET enable_indexscan=off; SET enable_indexonlyscan=off; SET enable_bitmapscan=off; SET enable_seqscan=on"); a=c.q('SELECT (%s)::text FROM ONLY %s WHERE %s ORDER BY 1'%(k,t,w))
        keys=c.q("SELECT string_agg('('||pg_get_indexdef('%s'::regclass,g,false)||')',',') FROM generate_series(1,%s) g"%(ix,n))[0]
        if u=='t':
            r=c.q('SELECT %s FROM ONLY %s WHERE %s GROUP BY %s HAVING count(*)>1 AND count(ROW(%s))>1'%(keys,t,w,keys,keys))
            if r: bad.append('duplicates in %s: %s'%(ix,r[:3]))
        c.q("SET enable_indexscan=on; SET enable_indexonlyscan=on; SET enable_seqscan=off; SET enable_sort=off"); b=sorted(c.q('SELECT (%s)::text FROM ONLY %s WHERE %s ORDER BY %s'%(k,t,w,k))); c.q('RESET ALL')
        if sorted(a)!=b: bad.append('index %s of %s: seq %s index %s'%(ix,t,a,b))
    return sorted(st),bad
def use(c):
    """write to every table: errors that a whole catalog never gives"""
    out=[]
    for l in c.q("SELECT quote_ident(nspname)||'.'||quote_ident(relname), c.oid FROM pg_class c JOIN pg_namespace n ON n.oid=relnamespace WHERE c.oid>=16384 AND relkind IN ('r','p') AND nspname !~ '^pg_' ORDER BY 1"):
        t,o=l.split('|'); cols=c.q("SELECT quote_ident(attname) FROM pg_attribute WHERE attrelid=%s AND attnum>0 AND NOT attisdropped AND attgenerated='' ORDER BY attnum"%o)
        for q in ['UPDATE %s SET %s=%s'%(t,x,x) for x in cols]+['INSERT INTO %s DEFAULT VALUES'%t,'DELETE FROM %s'%t]:
            c.q('BEGIN'); r=c.q(q,20); r2=c.q('SET CONSTRAINTS ALL IMMEDIATE') if not E(r) else r; c.q('ROLLBACK'); out.append('u %s -> %s'%(q,r if E(r) else r2))
    return out
