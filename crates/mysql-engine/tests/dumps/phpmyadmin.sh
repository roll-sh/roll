#!/bin/bash
# phpMyAdmin's export of the database `shop`, as its form asks for it: phpmyadmin.sh <container>
C="docker exec $1 curl -sS -b /tmp/c -c /tmp/c"; U=http://localhost/index.php
for _ in $(seq 30); do docker exec $1 curl -sf $U > /dev/null 2>&1 && break; sleep 1; done
token() { sed -n 's/.*name="token" value="\([^"]*\)".*/\1/p' | head -1; }
T=$($C $U | token)
$C -L --data-urlencode "pma_username=root" --data-urlencode "pma_password=x" --data-urlencode "server=1" --data-urlencode "token=$T" $U > /dev/null
T=$($C "$U?route=/database/export&db=shop" | token)
$C --data "db=shop&export_type=database&export_method=custom&quick_or_custom=custom&what=sql&output_format=sendit&asfile=sendit&charset=utf-8&compression=none&filename_template=x&structure_or_data_forced=0&aliases_new=&sql_header_comment=&sql_include_comments=y&sql_use_transaction=y&sql_compatibility=NONE&sql_structure_or_data=structure_and_data&sql_create_database=y&sql_drop_table=y&sql_create_table=y&sql_create_view=y&sql_procedure_function=y&sql_create_trigger=y&sql_if_not_exists=y&sql_auto_increment=y&sql_backquotes=y&sql_type=INSERT&sql_insert_syntax=both&sql_max_query_size=50000&sql_hex_for_binary=y&sql_utc_time=y" \
  $(for t in customers orders legacy 'we`ird "t"' log empty_one totals a_top people; do printf -- '--data-urlencode table_select[]=%s --data-urlencode table_structure[]=%s --data-urlencode table_data[]=%s ' x x x; done | head -c 0) \
  $(for t in customers orders legacy log empty_one totals a_top people; do echo "--data table_select[]=$t --data table_structure[]=$t --data table_data[]=$t"; done) \
  --data-urlencode "token=$T" "$U?route=/export"
