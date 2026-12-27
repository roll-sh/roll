set -e; mkdir -p ~/apps/hibernate/out; cd ~/apps/hibernate; J=~/apps/rt/jdk/bin; $J/javac -nowarn -proc:none -cp 'lib/*' -d out ~/apps/src/java/App.java 2>&1 | grep -v '^Note' || true
exec $J/java -cp 'out:lib/*' App
