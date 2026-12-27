#!/bin/bash
# Asks a MySQL server for its 8-bit character sets and collations: tools/uca.py's bytes.txt.
#   bytes.sh 'mysql -h127.0.0.1 -uroot' > bytes.txt
M="$1 -N --default-character-set=utf8mb4"
bytes="(with recursive r as (select 0 n union all select n+1 from r where n<255) select n from r) r"
$M -e "select concat(c.collation_name,' ',c.id,' ',c.character_set_name,' ',c.is_default) from information_schema.collations c join information_schema.character_sets s using(character_set_name) where s.maxlen=1 and c.character_set_name<>'binary' order by c.id" |
{ echo "set group_concat_max_len=1000000;"
  while read -r co id cs def; do
    byte="convert(unhex(lpad(hex(n),2,'0')) using $cs)"
    ask() { echo "select concat('$1 ',group_concat(hex($2) order by n separator ',')) from $bytes;"; }
    ask "collation $co $id $cs" "weight_string($byte collate $co)"
    [ "$def" = Yes ] && ask "upper $cs" "upper($byte)" && ask "lower $cs" "lower($byte)" && ask "chars $cs" "convert($byte using utf32)"
  done; } | $M
