#!/bin/sh
# Check that an `oreyard` program works on other Linux distributions, using Docker.
#
#   scripts/portable-check.sh target/x86_64-unknown-linux-musl/release/oreyard [image…]
#
# In each one, as a normal user and with nothing installed: list a (pretend) server, back up
# its world, change the world, put the backup back, and delete the server.
set -eu
binary=$(realpath "$1"); shift
images=${*:-ubuntu:20.04 debian:12 fedora:latest alpine:latest}

inside='
set -e
export HOME=/tmp/home OREYARD_HOME=/tmp/oreyard
server=$OREYARD_HOME/servers/test; mkdir -p $HOME $server/world
printf "type = \"paper\"\nversion = \"26.3\"\nmemory_mb = 2048\njava = 25\n" > $server/oreyard.toml
echo before > $server/world/level.dat
/oreyard --version
/oreyard list | grep test
/oreyard backup test
echo after > $server/world/level.dat
file=$(ls $OREYARD_HOME/backups/test | head -1)
/oreyard restore test "$file" --yes
test "$(cat $server/world/level.dat)" = before
/oreyard delete test --with-backups --yes
test ! -e $server
'
failed=0
for image in $images; do
    # Copied in, rather than shared, so this also works from inside another container.
    container=$(docker create --network none --user 1000:1000 "$image" sh -c "$inside")
    docker cp --quiet "$binary" "$container:/oreyard"
    if output=$(docker start --attach "$container" 2>&1); then
        echo "ok      $image"
    else
        echo "FAILED  $image"; echo "$output" | tail -20 | sed 's/^/    /'; failed=1
    fi
    docker rm --force "$container" >/dev/null
done
exit $failed
