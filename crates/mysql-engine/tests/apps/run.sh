#!/bin/bash
# Applications people really run, on the real MySQL without a root password at 127.0.0.1:PORT, or on roll mysql with one. Linux x86-64; needs node, python3
# and curl, no root. Everything else is downloaded into ~/apps, nothing of it into the repository.
#   run.sh setup                    the runtimes and the applications (some minutes, 6 GB)
#   run.sh check PORT [name ...]    runs them against PORT: which work
#                                   Roll mysql: ROLL_ROOT_PASSWORD=root run.sh check 5180 beside
#                                   cargo run -p mysql-server --example serve -- 127.0.0.1:5180 $(run.sh users)
#   run.sh capture PORT [name ...]  the same against the real 8.4.13, then what each sent, from its general log, as scripts for
#                                   tests/compat/sql/apps in ~/apps/scripts (read them before they go there)
# (`woocommerce` and `plugins` send some 4,500 statements, with their plugins' texts in them: those scripts aren't in the repository.)
# The command line tools (`tools`) are the real server's, in ~/ref/mysql (libraries beside them in lib).
cd "$(dirname "$0")" || exit 1
export S=~/apps/src R=~/apps/rt
export PATH=$R/php:$R/go/bin:$PATH COMPOSER_HOME=~/apps/composer COMPOSER_ALLOW_SUPERUSER=1 GOPATH=~/apps/gopath GOFLAGS=-mod=mod
L=$R/ruby/lib/ruby
ruby_() { LD_LIBRARY_PATH=$R/ruby/lib GEM_HOME=~/apps/gems GEM_PATH=~/apps/gems:$L/gems/3.4.0 RUBYLIB=$L/site_ruby/3.4.0:$L/3.4.0:$L/3.4.0/x86_64-linux PATH=$R/ruby/bin:$PATH "$@"; }
get() { mkdir -p "$2" && curl -sSfL "$1" | tar xz -C "$2" "${@:3}"; }  # URL, directory, options of tar

setup() {
  mkdir -p $R ~/apps/www ~/apps/node
  [ -x $R/go/bin/go ] || get "https://go.dev/dl/go1.27.5.linux-amd64.tar.gz" $R &
  [ -x $R/jre/bin/java ] || get https://api.adoptium.net/v3/binary/latest/21/ga/linux/x64/jre/hotspot/normal/eclipse $R/jre --strip-components=1 &
  [ -x $R/jdk/bin/javac ] || get https://api.adoptium.net/v3/binary/latest/21/ga/linux/x64/jdk/hotspot/normal/eclipse $R/jdk --strip-components=1 &
  [ -x $R/maven/bin/mvn ] || get https://archive.apache.org/dist/maven/maven-3/3.9.9/binaries/apache-maven-3.9.9-bin.tar.gz $R/maven --strip-components=1 &
  for p in woocommerce.11.4.1 wordpress-seo redirection wp-statistics; do
    [ -d ~/apps/plugins/${p%%.*} ] || { mkdir -p ~/apps/plugins && curl -sSfL https://downloads.wordpress.org/plugin/$p.zip -o ~/apps/plugins/$p.zip && python3 -m zipfile -e ~/apps/plugins/$p.zip ~/apps/plugins; } &
  done
  [ -x $R/php/php ] || get https://dl.static-php.dev/static-php-cli/bulk/php-8.4.23-cli-linux-x86_64.tar.gz $R/php &
  [ -f $R/metabase.jar ] || curl -sSfL https://downloads.metabase.com/latest/metabase.jar -o $R/metabase.jar &
  curl -sSfL https://getcomposer.org/download/latest-stable/composer.phar -o $R/composer.phar &
  curl -sSfL https://raw.githubusercontent.com/wp-cli/builds/gh-pages/phar/wp-cli.phar -o $R/wp.phar &
  [ -d ~/apps/www/wordpress ] || get https://wordpress.org/latest.tar.gz ~/apps/www &
  [ -d ~/apps/www/pma ] || get https://www.phpmyadmin.net/downloads/phpMyAdmin-latest-english.tar.gz ~/apps/www/pma --strip-components=1 &
  { [ -x ~/apps/py/bin/python ] || python3 -m venv ~/apps/py; ~/apps/py/bin/pip -q install pymysql django sqlalchemy alembic cryptography pandas; } &
  (cd ~/apps/node && { [ -f package.json ] || npm init -y >/dev/null; } && npm i --silent --no-fund --no-audit mysql2 typeorm reflect-metadata drizzle-orm drizzle-kit knex sequelize @prisma/client@6 prisma@6) &
  { [ -x $R/ruby/bin/ruby ] || get https://github.com/ruby/ruby-builder/releases/download/ruby-3.4.8/ruby-3.4.8-ubuntu-24.04-x64.tar.gz $R/ruby --strip-components=1 \
      || get https://github.com/ruby/ruby-builder/releases/download/toolcache/ruby-3.4.8-ubuntu-24.04.tar.gz $R/ruby --strip-components=1; } 2>/dev/null &
  wait
  # (That Ruby was built where libyaml is installed.)
  (Y=http://deb.debian.org/debian/pool/main/liby/libyaml; D=$(mktemp -d); cd "$D" && F=$(curl -sSf $Y/ | grep -o 'libyaml-0-2_[^"]*amd64.deb' | sort -u | tail -1) && curl -sSfO "$Y/$F" && dpkg -x "$F" . && cp -P usr/lib/x86_64-linux-gnu/libyaml* $R/ruby/lib/)
  ruby_ $R/ruby/bin/ruby $R/ruby/bin/gem install --no-document -q activerecord trilogy &
  (mkdir -p ~/apps/gorm && cp go/main.go ~/apps/gorm/ && cd ~/apps/gorm && { [ -f go.mod ] || go mod init gormapp; } && go get gorm.io/gorm gorm.io/driver/mysql && go build -o app .) 2>&1 | tail -2 &
  [ -f ~/apps/hibernate/lib/hibernate-core-7.4.18.Final.jar ] || (mkdir -p ~/apps/hibernate && cp java/pom.xml ~/apps/hibernate/ && cd ~/apps/hibernate \
    && JAVA_HOME=$R/jdk $R/maven/bin/mvn -q -B dependency:copy-dependencies -DoutputDirectory=lib) &
  [ -f ~/apps/www/laravel/vendor/autoload.php ] || php $R/composer.phar create-project -q --no-interaction --prefer-dist laravel/laravel ~/apps/www/laravel &
  wait
  ls $R ~/apps/www ~/apps/gems/gems ~/apps/gorm/app ~/apps/www/laravel/vendor/autoload.php
}

declare -A APPS=(
  [drizzle]="cd ~/apps/node && node drizzle.mjs" [typeorm]="cd ~/apps/node && node typeorm.cjs" [prisma]="bash ~/apps/node/prisma.sh" [nodeorms]="cd ~/apps/node && node more.cjs"
  [sqlalchemy]="~/apps/py/bin/python $S/py/alchemy.py" [django]="bash $S/py/djangoapp.sh" [gorm]="~/apps/gorm/app" [rails]="ruby_ $R/ruby/bin/ruby $S/ruby/rails.rb"
  [hibernate]="bash $S/java/hibernate.sh" [woocommerce]="bash $S/php/woocommerce.sh" [plugins]="bash $S/php/plugins.sh"
  [wordpress]="bash $S/php/wordpress.sh" [laravel]="bash $S/php/laravel.sh" [pma]="bash $S/php/pma.sh" [tools]="bash $S/tools.sh" [metabase]="~/apps/py/bin/python $S/metabase.py")

[ "$1" = users ] && { echo -n root:root; printf ' %s:app-pw' "${!APPS[@]}"; echo ' driver:p@ss:w/ord'; exit; }
[ "$1" = setup ] && { setup; exit; }
MODE=$1 PORT=$2; shift 2 || { sed -n '2,11p' "$0"; exit 2; }
# The programs name port 3307.
rm -rf $S && mkdir -p $S ~/apps/out && cp -r . $S/ && grep -rl 3307 $S | xargs sed -i "s/3307/$PORT/g" && cp $S/node/* ~/apps/node/
[ $# = 0 ] && set -- "${!APPS[@]}"
if [ -d ~/apps/gorm ]; then cp $S/go/main.go ~/apps/gorm/ && (cd ~/apps/gorm && go build -o app .); fi
export -f ruby_; export L
for a in "$@"; do ARGS+=("$a=${APPS[$a]:?no application $a}"); done
~/apps/py/bin/python $S/capture.py "$MODE" "$PORT" ~/apps/out "${ARGS[@]}"; rc=$?
[ "$MODE" = capture ] && ~/apps/py/bin/python $S/convert.py "$PORT" ~/apps/scripts "$@"
exit $rc
