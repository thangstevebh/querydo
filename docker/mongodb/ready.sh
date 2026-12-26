#!/bin/sh
# Healthy once a writable server answers with the test user. The first call after a start does the
# work; mongosh takes a second to start, so later ones only see that the port is open.
set -eu
dir=/run/qd-mongodb
mkdir -p "$dir"
if [ -f "$dir/ready" ]; then
  exec bash -c ': > /dev/tcp/127.0.0.1/27017'
fi
tls=
[ -f "$dir/ca.pem" ] && tls="--tls --tlsCAFile $dir/ca.pem"
shell() { mongosh --quiet --host localhost $tls -u "$1" -p qd_test --authenticationDatabase admin --eval "$2"; }
if [ -n "$tls" ]; then
  # Its name in the compose network, which a client outside cannot look up: as most real sets are.
  shell root 'try { rs.status() } catch (e) {
    if (e.codeName !== "NotYetInitialized") throw e;
    rs.initiate({ _id: "qd", members: [{ _id: 0, host: "mongodb:27017" }] })
  }' > /dev/null
fi
shell qd 'if (!db.hello().isWritablePrimary) quit(1)' > /dev/null
touch "$dir/ready"
