set -e; cd ~/apps/www/wordpress; rm -f wp-config.php; export PATH=~/apps/rt/php:$PATH; W="php ~/apps/rt/wp.phar --allow-root --skip-packages"; W="php -d memory_limit=512M $HOME/apps/rt/wp.phar"
$W config create --dbname=wordpress --dbuser=wordpress --dbpass=app-pw --dbhost=127.0.0.1:3307 --skip-check --force; $W config set DISABLE_WP_CRON true --raw; $W config set WP_HTTP_BLOCK_EXTERNAL true --raw
$W core install --url=http://127.0.0.1:8181 --title=T --admin_user=root --admin_password=pw --admin_email=r@x.io --skip-email
for i in 1 2 3; do $W post create --post_title="Post $i" --post_content="body $i" --post_status=publish --tags_input=a,b --post_category=1; done
$W post meta update 4 k v; $W post update 4 --post_title='It'"'"'s'; $W comment create --comment_post_ID=4 --comment_content=hi --comment_author=me; $W term create category news --slug=news; $W user create bob b@x.io --role=editor; $W option update blogdescription new
$W post list --s=body --format=ids; $W post delete 5 --force; $W user delete bob --yes --reassign=1; $W transient delete --all; $W db size --tables 2>/dev/null || true; $W search-replace 'body' 'text' --dry-run --precise >/dev/null; $W core update-db; $W cron event run --due-now || true
php -S 127.0.0.1:8181 -t . >/dev/null 2>&1 & P=$!; trap "kill $P" EXIT; sleep 4; J=$(mktemp)
for u in / '/?p=4' '/?s=text' '/?cat=1' '/?tag=a' '/?m=202612' '/?feed=rss2' '/?rest_route=/wp/v2/posts&per_page=2' '/?p=999'; do curl -s -m 30 -o /dev/null -w "%{http_code} $u\n" "http://127.0.0.1:8181$u"; done
curl -s -m 30 -c $J -b 'wordpress_test_cookie=WP%20Cookie%20check' -o /dev/null -d 'log=root&pwd=pw&testcookie=1' http://127.0.0.1:8181/wp-login.php
for u in index edit 'post.php?post=4&action=edit' upload edit-comments users options-general plugins site-health; do case $u in *php*) ;; *) u=$u.php;; esac; curl -s -m 60 -b $J -o /dev/null -w "%{http_code} admin/$u\n" "http://127.0.0.1:8181/wp-admin/$u"; done; echo OK
